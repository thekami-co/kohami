use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::AsyncWriteExt,
    sync::{Mutex, MutexGuard, watch},
};
use tokio_util::sync::CancellationToken;

use super::{
    RvcTuning,
    worker::{CustomVoice, Worker, WorkerConfig, interpreter},
};

mod archive;
mod plan;

use plan::{Installed, Plan, Target};

const ASSETS: &str = include_str!("../../voice/assets.json");
const DICTATION_ASSETS: &str = include_str!("../../voice/dictation-assets.json");
const SUPERTONIC_ASSETS: &str = include_str!("../../voice/supertonic-assets.json");
const DICTATION: &str = "dictation";
// Bump only when the shared Python worker contract changes, not on desktop updates.
const SHARED: &str = "speech-runtime-v1";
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
    runtime_packs: Vec<RvcRuntime>,
    #[serde(default)]
    shared_runtimes: Vec<Runtime>,
    assets: Vec<ModelAsset>,
}

#[derive(Deserialize)]
struct RvcRuntime {
    pack: Pack,
    backend: Backend,
    #[serde(flatten)]
    runtime: Runtime,
}

#[derive(Deserialize)]
struct Runtime {
    os: String,
    arch: String,
    fingerprint: String,
    unpacked_bytes: u64,
    parts: Vec<Source>,
}

fn valid_hash(digest: &str, len: usize) -> bool {
    digest.len() == len
        && digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Source {
    fn valid(&self) -> bool {
        self.bytes > 0 && valid_hash(&self.sha256, 64) && !self.revision.is_empty()
    }
}

impl Runtime {
    fn native(&self) -> bool {
        self.os == std::env::consts::OS && self.arch == std::env::consts::ARCH
    }

    fn validate(&self, backend: Option<Backend>, repo: &str, tag: &str) -> Result<()> {
        ensure!(
            valid_hash(&self.fingerprint, 64)
                && self.unpacked_bytes > 0
                && !self.parts.is_empty()
                && (backend.is_some() || self.parts.len() == 1),
            "Invalid voice runtime catalog."
        );
        let kind = backend.map_or("shared", Backend::install_key);
        let stem = format!(
            "https://github.com/{repo}/releases/download/{tag}/kohami-voice-{kind}-{}-{}.zip",
            self.os, self.arch
        );
        for (index, part) in self.parts.iter().enumerate() {
            let correct_url = if backend.is_some() {
                part.url == format!("{stem}.{:03}", index + 1)
            } else {
                part.url == stem
            };
            ensure!(
                part.valid() && correct_url,
                "Unverified voice runtime. Install the official Kohami release."
            );
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ModelAsset {
    path: PathBuf,
    #[serde(flatten)]
    source: Source,
    #[serde(skip)]
    reuse: Option<PathBuf>,
}

impl ModelAsset {
    fn validate(&self) -> Result<()> {
        let source = &self.source;
        ensure!(
            archive::safe_relative(&self.path)
                && source.valid()
                && valid_hash(&source.revision, 40)
                && source.url.starts_with("https://huggingface.co/")
                && source
                    .url
                    .contains(&format!("/resolve/{}/", source.revision)),
            "Invalid model source in the embedded voice catalog."
        );
        Ok(())
    }
}

#[derive(Deserialize)]
struct ModelCatalog {
    base_url: String,
    revision: String,
    subdirectory: Option<String>,
    license: String,
    files: Vec<CatalogFile>,
}

#[derive(Deserialize)]
struct CatalogFile {
    name: String,
    bytes: u64,
    sha256: String,
}

fn model_sources(manifest: &str, name: &str, required: &[&str]) -> Result<Vec<ModelAsset>> {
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
            let url = match &catalog.subdirectory {
                Some(subdirectory) => format!(
                    "{}/{}/{subdirectory}/{}",
                    catalog.base_url, catalog.revision, file.name
                ),
                None => format!("{}/{}/{}", catalog.base_url, catalog.revision, file.name),
            };
            ModelAsset {
                path: file.name.into(),
                source: Source {
                    url,
                    revision: catalog.revision.clone(),
                    license: catalog.license.clone(),
                    bytes: file.bytes,
                    sha256: file.sha256,
                },
                reuse: None,
            }
        })
        .collect())
}

fn dictation_sources() -> Result<Vec<ModelAsset>> {
    model_sources(DICTATION_ASSETS, DICTATION, &DICTATION_FILES)
}

fn supertonic_sources() -> Result<Vec<ModelAsset>> {
    model_sources(SUPERTONIC_ASSETS, SUPERTONIC, &SUPERTONIC_FILES)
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
        let installed = Installed::load(&root).ok();
        let shared = installed
            .as_ref()
            .is_some_and(|i| shared_runtime(&root, i).is_ok());
        let rvc = installed.as_ref().is_some_and(|i| {
            Backend::detect()
                .and_then(|backend| active_rvc(&root, i, backend, None))
                .is_ok()
        });
        let ready = |key| {
            shared
                && installed
                    .as_ref()
                    .is_some_and(|i| i.models(&root, key).is_ok())
        };
        let supertonic = ready(SUPERTONIC);
        let dictation = ready(DICTATION);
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

    pub fn offer(&self, pack: Pack) -> Result<InstallOffer> {
        Ok(Plan::prepare(
            &self.0.root,
            Target::Speech(pack),
            &CancellationToken::new(),
        )?
        .offer())
    }

    pub fn dictation_ready(&self) -> bool {
        self.0.dictation.load(Ordering::Acquire)
    }

    pub fn dictation_offer(&self) -> Result<InstallOffer> {
        Ok(Plan::prepare(&self.0.root, Target::Dictation, &CancellationToken::new())?.offer())
    }

    /// Compare only installed packs to this desktop's embedded, trusted catalog.
    /// Legacy installations may require local hashing; no network access.
    pub fn update_offer(&self) -> Result<Option<u64>> {
        let bytes = Plan::prepare(&self.0.root, Target::Update, &CancellationToken::new())?.bytes();
        Ok((bytes > 0).then_some(bytes))
    }

    pub async fn update(
        &self,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        self.run_install(Target::Update, cancel, progress).await
    }

    pub async fn install_dictation(
        &self,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        self.run_install(Target::Dictation, cancel, progress).await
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
            let installed = Installed::load(&root)?;
            Ok((
                shared_runtime(&root, &installed)?,
                installed.models(&root, DICTATION)?,
            ))
        })
        .await??;
        let worker = Worker::launch_dictation(&runtime, Some(&models), cancel).await?;
        *cached = Some(worker.clone());
        Ok(worker)
    }

    /// Install or repair the selected pack. Only an explicit UI action should call this.
    pub async fn install(
        &self,
        pack: Pack,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        self.run_install(Target::Speech(pack), cancel, progress)
            .await
    }

    async fn run_install(
        &self,
        target: Target,
        cancel: CancellationToken,
        progress: watch::Sender<InstallProgress>,
    ) -> Result<()> {
        let _guard = self.lock_install(&cancel).await?;
        let root = &self.0.root;
        let mut plan = {
            let root = root.clone();
            let stopped = cancel.clone();
            tokio::task::spawn_blocking(move || Plan::prepare(&root, target, &stopped)).await??
        };
        let total = plan.bytes();
        if total == 0 {
            return Ok(());
        }
        let cache = root.join("downloads");
        let versions = root.join("versions");
        let download = Download {
            cache: &cache,
            cancel: &cancel,
            progress: &progress,
            total,
        };
        download.report(InstallStage::Checking, 0);
        fs::create_dir_all(&cache).await?;
        fs::create_dir_all(&versions).await?;
        let versions = fs::canonicalize(versions).await?;
        let mut stages = Vec::new();
        let mut received = 0;
        if !plan.runtimes.is_empty() {
            let client = download_client(crate::updates::github_redirects())?;
            for (key, runtime) in plan.runtimes {
                let mut parts = Vec::with_capacity(runtime.parts.len());
                for part in runtime.parts {
                    parts.push(download.fetch(&client, &part, received).await?);
                    received += part.bytes;
                }
                download.report(InstallStage::Extracting, received);
                let stage = tempfile::Builder::new().prefix(key).tempdir_in(&versions)?;
                let dest = stage.path().join("runtime");
                let stopped = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    archive::extract(parts, &dest, runtime.unpacked_bytes, &stopped)
                })
                .await??;
                plan.installed
                    .set_runtime(key, stage.path(), runtime.fingerprint)?;
                stages.push(stage);
            }
        }
        // Probe the GPU before requesting the much larger dictation model.
        if target == Target::Dictation {
            let runtime = shared_runtime(root, &plan.installed)?;
            Worker::launch_dictation(&runtime, None, &cancel)
                .await?
                .shutdown()
                .await;
        }
        if !plan.models.is_empty() {
            let client = download_client(reqwest::redirect::Policy::limited(10))?;
            for (key, files) in plan.models {
                let stage = tempfile::Builder::new().prefix(key).tempdir_in(&versions)?;
                let models = stage.path().join("models");
                for asset in &files {
                    check_cancel(&cancel)?;
                    let source = &asset.source;
                    let cached;
                    let local = if let Some(path) = &asset.reuse {
                        path
                    } else {
                        cached = download.fetch(&client, source, received).await?;
                        received += source.bytes;
                        &cached
                    };
                    link_model(local, &models.join(&asset.path)).await?;
                }
                plan.installed.set_models(key, stage.path(), files)?;
                stages.push(stage);
            }
        }
        download.report(InstallStage::Loading, received);
        let (mut speech, mut dictation) = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice installation cancelled."),
            guards = async {
                (self.0.worker.lock().await, self.0.dictation_worker.lock().await)
            } => guards,
        };
        if (plan.supertonic || plan.rvc.is_some())
            && let Some((_, worker)) = speech.take()
        {
            worker.shutdown().await;
        }
        if plan.dictation
            && let Some(worker) = dictation.take()
        {
            worker.shutdown().await;
        }
        if plan.supertonic {
            let config = WorkerConfig::Supertonic {
                runtime: shared_runtime(root, &plan.installed)?,
                models: plan.installed.models(root, SUPERTONIC)?,
            };
            Worker::launch(&config, &cancel).await?.shutdown().await;
        }
        if let Some(backend) = plan.rvc {
            let config = active_rvc(root, &plan.installed, backend, None)?;
            Worker::launch(&config, &cancel).await?.shutdown().await;
        }
        let worker = if plan.dictation {
            let runtime = shared_runtime(root, &plan.installed)?;
            let models = plan.installed.models(root, DICTATION)?;
            Some(Worker::launch_dictation(&runtime, Some(&models), &cancel).await?)
        } else {
            None
        };
        let root = root.clone();
        let stopped = cancel.clone();
        let result =
            tokio::task::spawn_blocking(move || plan.installed.publish(&root, stages, &stopped))
                .await?;
        if let Err(error) = result {
            if let Some(worker) = worker {
                worker.shutdown().await;
            }
            return Err(error);
        }
        if let Some(worker) = worker {
            *dictation = Some(worker);
            self.0.dictation.store(true, Ordering::Release);
        }
        if plan.supertonic {
            self.0.supertonic.store(true, Ordering::Release);
        }
        if plan.rvc.is_some() {
            self.0.rvc.store(true, Ordering::Release);
        }
        download.report(InstallStage::Installed, received);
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
            let installed = Installed::load(&root)?;
            if custom.is_some() {
                active_rvc(&root, &installed, Backend::detect()?, custom)
            } else {
                Ok(WorkerConfig::Supertonic {
                    runtime: shared_runtime(&root, &installed)?,
                    models: installed.models(&root, SUPERTONIC)?,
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

fn shared_runtime(root: &Path, installed: &Installed) -> Result<PathBuf> {
    let runtime = installed.runtime(root, SHARED)?;
    validate_runtime(&runtime)?;
    Ok(runtime)
}

fn validate_runtime(runtime: &Path) -> Result<()> {
    let site_packages = if cfg!(windows) {
        "python/Lib/site-packages"
    } else {
        "python/lib/python3.11/site-packages"
    };
    ensure!(
        interpreter(runtime, "python/bin/python3.11").is_file()
            && runtime.join("dictation.py").is_file()
            && runtime
                .join(site_packages)
                .join("supertonic/__init__.py")
                .is_file(),
        "Some voice files are missing. Reinstall voice in Settings."
    );
    Ok(())
}

fn active_rvc(
    root: &Path,
    installed: &Installed,
    backend: Backend,
    custom: Option<(CustomVoice, RvcTuning)>,
) -> Result<WorkerConfig> {
    let runtime = installed.runtime(root, backend.install_key())?;
    ensure!(
        interpreter(&runtime, "python/bin/python3.12").is_file()
            && runtime.join("worker.py").is_file(),
        "Voice runtime files are missing. Repair voice."
    );
    Ok(WorkerConfig::Rvc {
        runtime,
        assets: installed.models(root, backend.install_key())?,
        backend: backend.name(),
        custom,
    })
}

async fn link_model(source: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest.parent().context("Model path must have a parent")?).await?;
    if fs::hard_link(source, dest).await.is_err() {
        fs::copy(source, dest).await?;
    }
    Ok(())
}

fn download_client(redirects: reqwest::redirect::Policy) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

struct Download<'a> {
    cache: &'a Path,
    cancel: &'a CancellationToken,
    progress: &'a watch::Sender<InstallProgress>,
    total: u64,
}

impl Download<'_> {
    async fn fetch(&self, client: &reqwest::Client, source: &Source, base: u64) -> Result<PathBuf> {
        let target = self.cache.join(&source.sha256);
        if fs::try_exists(&target).await? {
            let path = target.clone();
            let hash = source.sha256.clone();
            let size = source.bytes;
            let cancel = self.cancel.clone();
            if tokio::task::spawn_blocking(move || verified(&path, size, &hash, &cancel)).await?? {
                self.report(InstallStage::Downloading, base + source.bytes);
                return Ok(target);
            }
        }
        let mut response = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => bail!("Voice installation cancelled."),
            response = client.get(&source.url).send() => response.context("Could not reach the pinned voice download source")?.error_for_status()?,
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
        self.report(InstallStage::Downloading, base);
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
                self.report(InstallStage::Downloading, base + size);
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
        self.report(InstallStage::Downloading, base + size);
        Ok(target)
    }

    fn report(&self, stage: InstallStage, received: u64) {
        self.progress.send_replace(InstallProgress {
            stage,
            received,
            total: self.total,
        });
    }
}

fn verified(path: &Path, bytes: u64, sha256: &str, cancel: &CancellationToken) -> Result<bool> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if file.metadata()?.len() != bytes {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()) == sha256)
}

fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "Voice installation cancelled.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn updates_never_install_an_unselected_pack() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let voice = Voice::new(profile.path().to_owned());
        assert_eq!(voice.update_offer()?, None);
        let (progress, _) = watch::channel(InstallProgress::default());
        voice.update(CancellationToken::new(), progress).await?;
        assert!(!profile.path().join("voice").exists());
        Ok(())
    }

    #[test]
    fn github_runtime_sources_are_bound_to_release_and_part_number() -> Result<()> {
        let url = "https://github.com/team/app/releases/download/v1.2.3/kohami-voice-rvc-amd-linux-x86_64.zip.001";
        let mut runtime = Runtime {
            os: "linux".into(),
            arch: "x86_64".into(),
            fingerprint: "a".repeat(64),
            unpacked_bytes: 2048,
            parts: vec![Source {
                url: url.into(),
                revision: "f".repeat(40),
                bytes: 1024,
                sha256: "b".repeat(64),
                license: "test".into(),
            }],
        };
        let validate = |r: &Runtime| r.validate(Some(Backend::Amd), "team/app", "v1.2.3");
        validate(&runtime)?;
        for wrong in [
            url.replace("github.com", "github.com.example.org"),
            url.replace("team/app", "other/app"),
            url.replace("v1.2.3", "v1.2.4"),
            url.replace(".001", ".002"),
            url.replace("amd", "nvidia"),
        ] {
            runtime.parts[0].url = wrong;
            assert!(validate(&runtime).is_err());
        }
        runtime.parts[0].url = url.into();
        runtime.parts[0].sha256.clear();
        assert!(validate(&runtime).is_err());
        Ok(())
    }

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
            std::fs::File::create(path)?;
        }
        let error = Installed::default()
            .models(profile.path(), SUPERTONIC)
            .unwrap_err();
        assert!(error.to_string().contains("missing or incomplete"));
        Ok(())
    }

    #[test]
    fn dictation_reopen_requires_runtime_and_complete_models() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let models = root.join("versions/dictation-test/models");
        std::fs::create_dir_all(&models)?;
        std::fs::write(root.join(DICTATION), "dictation-test\n")?;
        // Put every file at the catalog length without writing model weights.
        for asset in dictation_sources()? {
            let file = std::fs::File::create(models.join(&asset.path))?;
            file.set_len(asset.source.bytes)?;
        }
        let runtime = root.join("versions/shared-test/runtime");
        std::fs::write(root.join(SHARED), "shared-test\n")?;
        let reopen = || Voice::new(profile.path().to_owned());
        assert!(!reopen().dictation_ready());

        let python = interpreter(&runtime, "python/bin/python3.11");
        std::fs::create_dir_all(python.parent().unwrap())?;
        std::fs::File::create(python)?;
        std::fs::File::create(runtime.join("dictation.py"))?;
        assert!(!reopen().dictation_ready());
        let package = runtime.join(if cfg!(windows) {
            "python/Lib/site-packages/supertonic"
        } else {
            "python/lib/python3.11/site-packages/supertonic"
        });
        std::fs::create_dir_all(&package)?;
        std::fs::File::create(package.join("__init__.py"))?;
        assert_eq!(
            reopen().offer(Pack::Supertonic)?.download_bytes,
            supertonic_sources()?
                .iter()
                .map(|file| file.source.bytes)
                .sum::<u64>()
        );
        assert!(reopen().dictation_ready());

        let truncated = models.join("decoder_joint.onnx.data");
        std::fs::File::create(&truncated)?;
        assert!(!reopen().dictation_ready());
        std::fs::remove_file(truncated)?;
        assert!(!reopen().dictation_ready());
        Ok(())
    }
}
