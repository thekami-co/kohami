use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, MutexGuard, watch},
};
use tokio_util::sync::CancellationToken;

use super::{
    RvcTuning,
    worker::{CustomVoice, Worker, WorkerConfig, interpreter},
};

const ASSETS: &str = include_str!("../../voice/assets.json");
const DICTATION_ASSETS: &str = include_str!("../../voice/dictation-assets.json");
const SUPERTONIC_ASSETS: &str = include_str!("../../voice/supertonic-assets.json");
const DICTATION: &str = "dictation";
const SUPERTONIC: &str = "supertonic";
const SUPERTONIC_FILES: [&str; 8] = [
    "LICENSE",
    "onnx/duration_predictor.onnx",
    "onnx/text_encoder.onnx",
    "onnx/vector_estimator.onnx",
    "onnx/vocoder.onnx",
    "onnx/tts.json",
    "onnx/unicode_indexer.json",
    "voice_styles/F1.json",
];
const DICTATION_FILES: [&str; 5] = [
    "encoder.onnx",
    "encoder.onnx.data",
    "decoder_joint.onnx",
    "decoder_joint.onnx.data",
    "tokenizer.model",
];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pack {
    Rvc,
    Supertonic,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Backend {
    Nvidia,
    Amd,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Nvidia => "nvidia",
            Self::Amd => "amd",
        }
    }

    fn install_key(self) -> &'static str {
        match self {
            Self::Nvidia => "rvc-nvidia",
            Self::Amd => "rvc-amd",
        }
    }

    fn detect() -> Result<Self> {
        ensure!(
            cfg!(all(
                target_arch = "x86_64",
                any(target_os = "windows", target_os = "linux")
            )),
            "RVC requires Linux or Windows x86-64."
        );
        gpu_backend().context("RVC requires a supported NVIDIA or AMD GPU. Intel and CPU-only speech are not supported.")
    }
}

#[cfg(target_os = "linux")]
fn gpu_backend() -> Option<Backend> {
    let mut amd = false;
    for device in std::fs::read_dir("/sys/bus/pci/devices").ok()?.flatten() {
        let path = device.path();
        if !std::fs::read_to_string(path.join("class")).is_ok_and(|class| class.starts_with("0x03"))
        {
            continue;
        }
        match std::fs::read_to_string(path.join("vendor"))
            .as_deref()
            .map(str::trim)
        {
            Ok("0x10de") => return Some(Backend::Nvidia),
            Ok("0x1002") => amd = true,
            _ => {}
        }
    }
    amd.then_some(Backend::Amd)
}

#[cfg(windows)]
fn gpu_backend() -> Option<Backend> {
    #[repr(C)]
    struct DisplayDevice {
        size: u32,
        name: [u16; 32],
        description: [u16; 128],
        flags: u32,
        device_id: [u16; 128],
        device_key: [u16; 128],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayDevicesW(
            device: *const u16,
            index: u32,
            adapter: *mut DisplayDevice,
            flags: u32,
        ) -> i32;
    }

    let mut amd = false;
    for index in 0.. {
        // DISPLAY_DEVICEW contains only integers, and requires cb set before the call.
        let mut adapter: DisplayDevice = unsafe { std::mem::zeroed() };
        adapter.size = std::mem::size_of::<DisplayDevice>() as u32;
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut adapter, 0) } == 0 {
            break;
        }
        for id in adapter.device_id.windows(8) {
            if id.iter().copied().eq("VEN_10DE".encode_utf16()) {
                return Some(Backend::Nvidia);
            }
            if id.iter().copied().eq("VEN_1002".encode_utf16()) {
                amd = true;
            }
        }
    }
    amd.then_some(Backend::Amd)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn gpu_backend() -> Option<Backend> {
    None
}

#[derive(Clone, Debug, Deserialize)]
pub struct Source {
    pub url: String,
    pub revision: String,
    pub bytes: u64,
    pub sha256: String,
    pub license: String,
}

#[derive(Clone, Debug)]
pub struct InstallOffer {
    pub download_bytes: u64,
    pub disk_bytes: u64,
    pub sources: Vec<Source>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstallStage {
    #[default]
    Checking,
    Downloading,
    Extracting,
    Loading,
    Installed,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InstallProgress {
    pub stage: InstallStage,
    pub received: u64,
    pub total: u64,
}

#[derive(Deserialize)]
struct Manifest {
    runtime_packs: Vec<Runtime>,
    assets: Vec<ModelAsset>,
}

#[derive(Deserialize)]
struct Runtime {
    pack: Pack,
    os: String,
    arch: String,
    backend: Backend,
    unpacked_bytes: u64,
    parts: Vec<Source>,
}

#[derive(Deserialize)]
struct ModelAsset {
    path: PathBuf,
    #[serde(flatten)]
    source: Source,
}

#[derive(Deserialize)]
struct ModelCatalog {
    base_url: String,
    revision: String,
    license: String,
    files: Vec<CatalogFile>,
}

#[derive(Deserialize)]
struct CatalogFile {
    name: String,
    bytes: u64,
    sha256: String,
}

fn model_sources(
    manifest: &str,
    name: &str,
    prefix: &str,
    required: &[&str],
) -> Result<Vec<(String, Source)>> {
    let catalog: ModelCatalog = serde_json::from_str(manifest)
        .with_context(|| format!("Invalid embedded {name} catalog"))?;
    ensure!(
        catalog.files.len() == required.len()
            && required
                .iter()
                .all(|name| catalog.files.iter().any(|file| file.name == *name)),
        "The {name} catalog is missing required model files."
    );
    Ok(catalog
        .files
        .into_iter()
        .map(|file| {
            let url = format!(
                "{}/{}/{prefix}{}",
                catalog.base_url, catalog.revision, file.name
            );
            (
                file.name,
                Source {
                    url,
                    revision: catalog.revision.clone(),
                    license: catalog.license.clone(),
                    bytes: file.bytes,
                    sha256: file.sha256,
                },
            )
        })
        .collect())
}

fn dictation_sources() -> Result<Vec<(String, Source)>> {
    model_sources(DICTATION_ASSETS, DICTATION, "onnx_fp32/", &DICTATION_FILES)
}

fn supertonic_sources() -> Result<Vec<(String, Source)>> {
    model_sources(SUPERTONIC_ASSETS, SUPERTONIC, "", &SUPERTONIC_FILES)
}

fn model_offer(sources: Vec<(String, Source)>) -> InstallOffer {
    let download_bytes = sources.iter().map(|(_, source)| source.bytes).sum::<u64>();
    InstallOffer {
        download_bytes,
        disk_bytes: download_bytes * 2,
        sources: sources.into_iter().map(|(_, source)| source).collect(),
    }
}

fn manifest(pack: Pack, backend: Backend) -> Result<(Runtime, Vec<ModelAsset>)> {
    let manifest: Manifest =
        serde_json::from_str(ASSETS).context("Invalid embedded voice catalog")?;
    let runtime = manifest
        .runtime_packs
        .into_iter()
        .find(|record| {
            record.pack == pack
                && record.backend == backend
                && record.os == std::env::consts::OS
                && record.arch == std::env::consts::ARCH
        })
        .ok_or_else(|| {
            anyhow!(
                "No verified RVC runtime for this GPU is published for this build and platform."
            )
        })?;
    ensure!(
        !runtime.parts.is_empty() && runtime.parts.iter().all(|part| part.bytes > 0),
        "Invalid RVC runtime parts in the embedded voice catalog."
    );
    Ok((runtime, manifest.assets))
}

#[derive(Clone)]
pub struct Voice(Arc<Inner>);

struct Inner {
    root: PathBuf,
    rvc: AtomicBool,
    supertonic: AtomicBool,
    dictation: AtomicBool,
    install: Mutex<()>,
    worker: Mutex<Option<(WorkerConfig, Worker)>>,
    dictation_worker: Mutex<Option<Worker>>,
}

impl Voice {
    /// `data_dir` is the same app-private directory as the chat database.
    pub fn new(data_dir: PathBuf) -> Self {
        let root = data_dir.join("voice");
        let rvc = Backend::detect()
            .and_then(|backend| active(&root, backend))
            .is_ok();
        let supertonic = supertonic_runtime()
            .and_then(|_| active_supertonic(&root))
            .is_ok();
        let dictation = active_dictation(&root).is_ok();
        Self(Arc::new(Inner {
            root,
            rvc: AtomicBool::new(rvc),
            supertonic: AtomicBool::new(supertonic),
            dictation: AtomicBool::new(dictation),
            install: Mutex::new(()),
            worker: Mutex::new(None),
            dictation_worker: Mutex::new(None),
        }))
    }

    pub fn ready(&self, pack: Pack) -> bool {
        match pack {
            Pack::Rvc => self.0.rvc.load(Ordering::Acquire),
            Pack::Supertonic => self.0.supertonic.load(Ordering::Acquire),
        }
    }

    pub fn offer(pack: Pack) -> Result<InstallOffer> {
        if pack == Pack::Supertonic {
            supertonic_runtime()?;
            return Ok(model_offer(supertonic_sources()?));
        }

        let (runtime, models) = manifest(pack, Backend::detect()?)?;
        let archives = runtime.parts.iter().map(|part| part.bytes).sum::<u64>();
        let assets = models.iter().map(|m| m.source.bytes).sum::<u64>();
        Ok(InstallOffer {
            download_bytes: archives + assets,
            disk_bytes: archives + runtime.unpacked_bytes + assets * 2,
            sources: runtime
                .parts
                .into_iter()
                .chain(models.into_iter().map(|m| m.source))
                .collect(),
        })
    }

    pub fn dictation_ready(&self) -> bool {
        self.0.dictation.load(Ordering::Acquire)
    }

    pub fn dictation_offer(&self) -> Result<InstallOffer> {
        dictation_runtime()?;
        Ok(model_offer(dictation_sources()?))
    }

    pub async fn install_dictation(
        &self,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        let _guard = self.lock_install(&cancel).await?;
        let runtime = dictation_runtime()?;
        let sources = dictation_sources()?;
        let total = sources.iter().map(|(_, source)| source.bytes).sum();
        progress.send_replace(InstallProgress {
            stage: InstallStage::Checking,
            received: 0,
            total,
        });
        // Exercise a GPU kernel before connecting to the download source.
        let probe = Worker::launch_dictation(&runtime, None, &cancel).await?;
        probe.shutdown().await;
        check_cancel(&cancel)?;
        let root = &self.0.root;
        let (cache, stage) = prepare_stage(root, "dictation-").await?;
        let models = stage.path().join("models");
        let download = Download {
            client: &download_client()?,
            cache: &cache,
            cancel: &cancel,
            progress: &progress,
            total,
        };
        let mut received = 0;
        for (name, source) in sources {
            download
                .materialize(&source, &models.join(name), received)
                .await?;
            received += source.bytes;
        }
        progress.send_replace(InstallProgress {
            stage: InstallStage::Loading,
            received,
            total,
        });
        let mut cached = self.0.dictation_worker.lock().await;
        check_cancel(&cancel)?;
        if let Some(previous) = cached.take() {
            previous.shutdown().await;
        }
        let worker = Worker::launch_dictation(&runtime, Some(&models), &cancel).await?;
        if let Err(error) = check_cancel(&cancel) {
            worker.shutdown().await;
            return Err(error);
        }
        publish(stage, root, DICTATION).await?;
        *cached = Some(worker);
        self.0.dictation.store(true, Ordering::Release);
        progress.send_replace(InstallProgress {
            stage: InstallStage::Installed,
            received,
            total,
        });
        Ok(())
    }

    pub async fn dictation_worker(&self, cancel: &CancellationToken) -> Result<Worker> {
        let mut cached = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice operation cancelled."),
            guard = self.0.dictation_worker.lock() => guard,
        };
        if let Some(worker) = cached.as_ref().filter(|worker| worker.running()) {
            return Ok(worker.clone());
        }
        let root = self.0.root.clone();
        let (runtime, models) = tokio::task::spawn_blocking(move || -> Result<_> {
            Ok((dictation_runtime()?, active_dictation(&root)?))
        })
        .await??;
        let worker = Worker::launch_dictation(&runtime, Some(&models), cancel).await?;
        *cached = Some(worker.clone());
        Ok(worker)
    }

    async fn install_supertonic(
        &self,
        cancel: &CancellationToken,
        progress: &watch::Sender<InstallProgress>,
    ) -> Result<()> {
        let runtime = supertonic_runtime()?;
        let sources = supertonic_sources()?;
        let total = sources.iter().map(|(_, source)| source.bytes).sum();
        progress.send_replace(InstallProgress {
            stage: InstallStage::Checking,
            received: 0,
            total,
        });
        let root = &self.0.root;
        let (cache, stage) = prepare_stage(root, "supertonic-").await?;
        let models = stage.path().join("models");
        let download = Download {
            client: &download_client()?,
            cache: &cache,
            cancel,
            progress,
            total,
        };
        let mut received = 0;
        for (name, source) in sources {
            download
                .materialize(&source, &models.join(name), received)
                .await?;
            received += source.bytes;
        }
        progress.send_replace(InstallProgress {
            stage: InstallStage::Loading,
            received,
            total,
        });
        let config = WorkerConfig::Supertonic { runtime, models };
        Worker::launch(&config, cancel).await?.shutdown().await;
        check_cancel(cancel)?;
        publish(stage, root, SUPERTONIC).await?;
        self.0.supertonic.store(true, Ordering::Release);
        progress.send_replace(InstallProgress {
            stage: InstallStage::Installed,
            received,
            total,
        });
        Ok(())
    }

    /// Install or repair the selected pack. Only an explicit UI action should call this.
    pub async fn install(
        &self,
        pack: Pack,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        let _guard = self.lock_install(&cancel).await?;
        if pack == Pack::Supertonic {
            return self.install_supertonic(&cancel, &progress).await;
        }
        let backend = Backend::detect()?;
        let (runtime, models) = manifest(pack, backend)?;
        let total = runtime.parts.iter().map(|part| part.bytes).sum::<u64>()
            + models.iter().map(|a| a.source.bytes).sum::<u64>();
        progress.send_replace(InstallProgress {
            stage: InstallStage::Checking,
            received: 0,
            total,
        });
        let root = &self.0.root;
        let (cache, stage) = prepare_stage(root, backend.install_key()).await?;
        let download = Download {
            client: &download_client()?,
            cache: &cache,
            cancel: &cancel,
            progress: &progress,
            total,
        };
        let mut parts = Vec::with_capacity(runtime.parts.len());
        let mut received = 0;
        for part in runtime.parts {
            parts.push(download.fetch(&part, received).await?);
            received += part.bytes;
        }
        let assets = stage.path().join("models");
        for asset in models {
            ensure!(
                safe_relative(&asset.path),
                "Invalid model path in the embedded voice catalog"
            );
            download
                .materialize(&asset.source, &assets.join(asset.path), received)
                .await?;
            received += asset.source.bytes;
        }
        progress.send_replace(InstallProgress {
            stage: InstallStage::Extracting,
            received,
            total,
        });
        let runtime_path = stage.path().join("runtime");
        let stopped = cancel.clone();
        let runtime_path = tokio::task::spawn_blocking(move || -> Result<_> {
            let archive = ArchiveParts::open(parts)?;
            extract(archive, &runtime_path, runtime.unpacked_bytes, &stopped)?;
            Ok(runtime_path)
        })
        .await??;
        progress.send_replace(InstallProgress {
            stage: InstallStage::Loading,
            received,
            total,
        });
        let config = WorkerConfig::Rvc {
            runtime: runtime_path,
            assets,
            backend: backend.name(),
            custom: None,
        };
        let mut cached = self.0.worker.lock().await;
        check_cancel(&cancel)?;
        if let Some((_, previous)) = cached.take() {
            previous.shutdown().await;
        }
        Worker::launch(&config, &cancel).await?.shutdown().await;
        check_cancel(&cancel)?;
        publish(stage, root, backend.install_key()).await?;
        self.0.rvc.store(true, Ordering::Release);
        progress.send_replace(InstallProgress {
            stage: InstallStage::Installed,
            received,
            total,
        });
        Ok(())
    }

    async fn lock_install(&self, cancel: &CancellationToken) -> Result<MutexGuard<'_, ()>> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice installation cancelled."),
            guard = self.0.install.lock() => Ok(guard),
        }
    }

    pub(crate) async fn worker_with_cancel(
        &self,
        custom: Option<(CustomVoice, RvcTuning)>,
        cancel: &CancellationToken,
    ) -> Result<Worker> {
        let mut cached = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice operation cancelled."),
            guard = self.0.worker.lock() => guard,
        };
        let root = self.0.root.clone();
        let config = tokio::task::spawn_blocking(move || -> Result<_> {
            if custom.is_some() {
                let backend = Backend::detect()?;
                let rvc = active(&root, backend)?;
                Ok(WorkerConfig::Rvc {
                    runtime: rvc.join("runtime"),
                    assets: rvc.join("models"),
                    backend: backend.name(),
                    custom,
                })
            } else {
                Ok(WorkerConfig::Supertonic {
                    runtime: supertonic_runtime()?,
                    models: active_supertonic(&root)?,
                })
            }
        })
        .await??;
        if let Some((existing, worker)) = cached.as_ref()
            && *existing == config
            && worker.running()
        {
            return Ok(worker.clone());
        }
        if let Some((_, previous)) = cached.take() {
            previous.shutdown().await;
        }
        let worker = Worker::launch(&config, cancel).await?;
        *cached = Some((config, worker.clone()));
        Ok(worker)
    }
}

fn bundled_voice_runtime() -> Result<PathBuf> {
    let executable = std::env::current_exe().context("Could not locate the Kohami app")?;
    Ok(executable.with_file_name("dictation-runtime"))
}

fn supertonic_runtime() -> Result<PathBuf> {
    let runtime = bundled_voice_runtime()?;
    let site_packages = if cfg!(windows) {
        "python/Lib/site-packages"
    } else {
        "python/lib/python3.11/site-packages"
    };
    ensure!(
        interpreter(&runtime, "python/bin/python3.11").is_file()
            && runtime
                .join(site_packages)
                .join("supertonic/__init__.py")
                .is_file(),
        "Supertonic requires the bundled CPU voice runtime. Use a Kohami desktop build that includes it."
    );
    Ok(runtime)
}

fn active_supertonic(root: &Path) -> Result<PathBuf> {
    let models = installed_version(root, SUPERTONIC, "Install Supertonic in Voice settings.")?
        .join("models");
    ensure!(
        supertonic_sources()?.into_iter().all(|(name, source)| {
            models
                .join(name)
                .metadata()
                .is_ok_and(|file| file.is_file() && file.len() == source.bytes)
        }),
        "Some Supertonic model files are missing or incomplete. Reinstall Supertonic in Voice settings."
    );
    Ok(models)
}

fn dictation_runtime() -> Result<PathBuf> {
    let runtime = bundled_voice_runtime()?;
    ensure!(
        interpreter(&runtime, "python/bin/python3.11").is_file()
            && runtime.join("dictation.py").is_file(),
        "Dictation requires the bundled GPU runtime. Use a Kohami desktop build that includes it."
    );
    Ok(runtime)
}

fn active_dictation(root: &Path) -> Result<PathBuf> {
    let dir = installed_version(
        root,
        DICTATION,
        "Install offline dictation in Voice settings.",
    )?;
    let models = dir.join("models");
    ensure!(
        DICTATION_FILES
            .iter()
            .all(|name| models.join(name).is_file()),
        "Some dictation model files are missing. Reinstall dictation in Voice settings."
    );
    Ok(models)
}

async fn prepare_stage(root: &Path, prefix: &str) -> Result<(PathBuf, tempfile::TempDir)> {
    let cache = root.join("downloads");
    let versions = root.join("versions");
    fs::create_dir_all(&cache)
        .await
        .context("Could not create the voice download directory")?;
    fs::create_dir_all(&versions)
        .await
        .context("Could not create the voice installation directory")?;
    let versions = fs::canonicalize(versions).await?;
    let stage = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(versions)?;
    Ok((cache, stage))
}

async fn publish(stage: tempfile::TempDir, root: &Path, key: &'static str) -> Result<()> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let version = stage
            .path()
            .file_name()
            .context("Voice stage has no directory name")?;
        let mut pointer = tempfile::NamedTempFile::new_in(&root)?;
        writeln!(pointer, "{}", version.to_string_lossy())?;
        pointer.as_file().sync_all()?;
        pointer
            .persist(root.join(key))
            .context("Could not activate this voice installation")?;
        let _ = stage.keep();
        Ok(())
    })
    .await?
}

fn installed_version(root: &Path, key: &str, missing: &'static str) -> Result<PathBuf> {
    let version = std::fs::read_to_string(root.join(key)).context(missing)?;
    let version = Path::new(version.trim());
    ensure!(
        matches!(version.components().next(), Some(Component::Normal(_)))
            && version.components().count() == 1,
        "Voice installation entry is invalid. Repair voice."
    );
    let dir = root.join("versions").join(version);
    std::fs::canonicalize(dir).context("Could not find the voice installation directory")
}

fn active(root: &Path, backend: Backend) -> Result<PathBuf> {
    let dir = installed_version(
        root,
        backend.install_key(),
        "Install RVC before using speech.",
    )?;
    let runtime = dir.join("runtime");
    ensure!(
        interpreter(&runtime, "python/bin/python3.12").is_file()
            && runtime.join("worker.py").is_file()
            && dir.join("models").is_dir(),
        "Voice runtime files are missing. Repair voice."
    );
    Ok(dir)
}

fn download_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(10))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

struct Download<'a> {
    client: &'a reqwest::Client,
    cache: &'a Path,
    cancel: &'a CancellationToken,
    progress: &'a watch::Sender<InstallProgress>,
    total: u64,
}

impl Download<'_> {
    async fn materialize(&self, source: &Source, dest: &Path, base: u64) -> Result<()> {
        let cached = self.fetch(source, base).await?;
        fs::create_dir_all(dest.parent().context("Model path must have a parent")?).await?;
        if fs::hard_link(&cached, dest).await.is_err() {
            fs::copy(&cached, dest).await?;
        }
        Ok(())
    }

    async fn fetch(&self, source: &Source, base: u64) -> Result<PathBuf> {
        ensure!(
            source.sha256.len() == 64
                && source.sha256.bytes().all(|c| c.is_ascii_hexdigit())
                && source.bytes > 0
                && !source.revision.is_empty(),
            "Invalid source record in the embedded voice catalog"
        );
        let target = self.cache.join(&source.sha256);
        if verified(&target, source, self.cancel).await? {
            self.report(base + source.bytes);
            return Ok(target);
        }
        let mut response = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("Voice installation cancelled."),
            response = self.client.get(&source.url).send() => response.context("Could not reach the pinned voice download source")?.error_for_status()?,
        };
        if let Some(length) = response.content_length() {
            ensure!(
                length == source.bytes,
                "Voice download size did not match the published catalog."
            );
        }
        let file = tempfile::NamedTempFile::new_in(self.cache)?;
        let mut writer = fs::File::from_std(file.reopen()?);
        let mut hasher = Sha256::new();
        let mut size = 0;
        let mut last_report = Instant::now();
        self.report(base);
        while let Some(chunk) = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("Voice installation cancelled."),
            chunk = response.chunk() => chunk.context("Voice download stopped. Retry installation.")?,
        } {
            size += chunk.len() as u64;
            ensure!(
                size <= source.bytes,
                "Voice download exceeded its published size."
            );
            hasher.update(&chunk);
            writer.write_all(&chunk).await?;
            if last_report.elapsed() >= Duration::from_millis(50) {
                self.report(base + size);
                last_report = Instant::now();
            }
        }
        ensure!(
            size == source.bytes && format!("{:x}", hasher.finalize()) == source.sha256,
            "Voice download did not match the published SHA-256. Retry installation."
        );
        writer.sync_all().await?;
        drop(writer);
        file.persist(&target)
            .context("Could not save the verified voice download")?;
        self.report(base + size);
        Ok(target)
    }

    fn report(&self, received: u64) {
        self.progress.send_replace(InstallProgress {
            stage: InstallStage::Downloading,
            received,
            total: self.total,
        });
    }
}

async fn verified(path: &Path, source: &Source, cancel: &CancellationToken) -> Result<bool> {
    let mut file = match fs::File::open(path).await {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if file.metadata().await?.len() != source.bytes {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()) == source.sha256)
}

fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "Voice installation cancelled.");
    Ok(())
}

fn safe_relative(path: &Path) -> bool {
    path.components().next().is_some()
        && path.components().all(|part| match part {
            Component::Normal(name) => name.to_str().is_some_and(|s| {
                if s.contains(['\\', ':', '\0']) || s.ends_with(['.', ' ']) {
                    return false;
                }
                let base = s.split('.').next().unwrap_or(s).to_ascii_uppercase();
                !matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                    && !base
                        .strip_prefix("COM")
                        .or_else(|| base.strip_prefix("LPT"))
                        .is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'))
            }),
            _ => false,
        })
}

// A single ZIP transported as GitHub release assets below the per-file size limit.
struct ArchiveParts {
    files: Vec<(File, u64)>,
    offset: u64,
    len: u64,
}

impl ArchiveParts {
    fn open(paths: Vec<PathBuf>) -> Result<Self> {
        let mut files = Vec::with_capacity(paths.len());
        let mut len = 0;
        for path in paths {
            let file = File::open(path)?;
            len += file.metadata()?.len();
            files.push((file, len));
        }
        Ok(Self {
            files,
            offset: 0,
            len,
        })
    }
}

impl Read for ArchiveParts {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let index = self.files.partition_point(|(_, end)| *end <= self.offset);
        let start = index
            .checked_sub(1)
            .map_or(0, |previous| self.files[previous].1);
        let Some((file, _)) = self.files.get_mut(index) else {
            return Ok(0);
        };
        file.seek(SeekFrom::Start(self.offset - start))?;
        let bytes = file.read(output)?;
        self.offset += bytes as u64;
        Ok(bytes)
    }
}

impl Seek for ArchiveParts {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.offset = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid archive seek"))?;
        Ok(self.offset)
    }
}

fn extract(
    archive: ArchiveParts,
    dest: &Path,
    expected_size: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut archive = zip::ZipArchive::new(io::BufReader::new(archive))?;
    ensure!(
        archive.len() <= 100_000,
        "Voice archive contains too many files"
    );
    std::fs::create_dir(dest)?;
    let mut size = 0u64;
    let mut buffer = vec![0; 128 * 1024];
    for number in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive.by_index(number)?;
        let path = entry
            .enclosed_name()
            .context("Voice archive contains an invalid path")?;
        ensure!(
            safe_relative(&path) && !entry.is_symlink(),
            "Voice archive contains an unsafe entry"
        );
        let output = dest.join(path);
        if entry.is_dir() {
            std::fs::create_dir_all(output)?;
            continue;
        }
        ensure!(
            entry.is_file() && entry.size() <= expected_size.saturating_sub(size),
            "Voice archive exceeded its unpacked size"
        );
        std::fs::create_dir_all(
            output
                .parent()
                .context("Voice archive entry must have a parent")?,
        )?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(output)?;
        loop {
            check_cancel(cancel)?;
            let bytes = entry.read(&mut buffer)?;
            if bytes == 0 {
                break;
            }
            size += bytes as u64;
            ensure!(
                size <= expected_size,
                "Voice archive exceeded its unpacked size"
            );
            file.write_all(&buffer[..bytes])?;
        }
        #[cfg(unix)]
        if entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
    }
    ensure!(
        size == expected_size,
        "Voice archive did not match its unpacked size"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_dictation_install_leaves_the_profile_unmodified() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let voice = Voice::new(profile.path().to_owned());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (progress, _) = watch::channel(InstallProgress::default());
        let error = voice.install_dictation(cancel, progress).await.unwrap_err();
        assert_eq!(error.to_string(), "Voice installation cancelled.");
        assert!(!voice.dictation_ready());
        assert!(!profile.path().join("voice").exists());
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_supertonic_install_leaves_the_profile_unmodified() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let voice = Voice::new(profile.path().to_owned());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (progress, _) = watch::channel(InstallProgress::default());
        let error = voice
            .install(Pack::Supertonic, cancel, progress)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Voice installation cancelled.");
        assert!(!voice.ready(Pack::Supertonic));
        assert!(!profile.path().join("voice").exists());
        Ok(())
    }

    #[test]
    fn truncated_supertonic_model_requires_repair() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let models = profile.path().join("versions/supertonic-test/models");
        std::fs::write(profile.path().join(SUPERTONIC), "supertonic-test\n")?;
        for path in SUPERTONIC_FILES {
            let path = models.join(path);
            std::fs::create_dir_all(path.parent().unwrap())?;
            File::create(path)?;
        }
        let error = active_supertonic(profile.path()).unwrap_err();
        assert!(error.to_string().contains("missing or incomplete"));
        Ok(())
    }

    #[test]
    fn incomplete_dictation_install_requires_repair_after_reopen() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let models = root.join("versions/dictation-test/models");
        std::fs::create_dir_all(&models)?;
        std::fs::write(root.join(DICTATION), "dictation-test\n")?;
        for name in DICTATION_FILES {
            std::fs::write(models.join(name), b"test weights")?;
        }
        assert!(Voice::new(profile.path().to_owned()).dictation_ready());
        std::fs::remove_file(models.join("decoder_joint.onnx.data"))?;
        assert!(!Voice::new(profile.path().to_owned()).dictation_ready());
        Ok(())
    }

    #[test]
    fn extracts_zip_entries_across_release_parts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let report = b"Known RVC archive contents split across GitHub release parts";
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("models/pin", zip::write::SimpleFileOptions::default())?;
        zip.write_all(report)?;
        let parts = zip
            .finish()?
            .into_inner()
            .chunks(17)
            .enumerate()
            .map(|(index, bytes)| {
                let file = temp.path().join(format!("part-{index}"));
                std::fs::write(&file, bytes)?;
                Ok(file)
            })
            .collect::<Result<Vec<_>>>()?;
        let dest = temp.path().join("unpacked");
        extract(
            ArchiveParts::open(parts)?,
            &dest,
            report.len() as u64,
            &CancellationToken::new(),
        )?;
        assert_eq!(std::fs::read(dest.join("models/pin"))?, report);
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_archive_paths_on_both_platforms() {
        for path in [
            "../worker.py",
            "python/../../worker.py",
            "/worker.py",
            "python\\..\\worker.py",
            "C:/worker.py",
            "runtime/worker.py ",
            "runtime/con.txt",
        ] {
            assert!(!safe_relative(Path::new(path)), "accepted {path}");
        }
        assert!(safe_relative(Path::new("python/bin/python3.12")));
    }
}
