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
    ComputeStatus, RvcTuning,
    worker::{CustomVoice, Worker, WorkerConfig},
};

mod plan;

use plan::{Installed, Plan, Target};

const ASSETS: &str = include_str!("../../voice/assets.json");
const DICTATION_ASSETS: &str = include_str!("../../voice/dictation-assets.json");
const SUPERTONIC_ASSETS: &str = include_str!("../../voice/supertonic-assets.json");
const DICTATION: &str = "dictation";
const RVC: &str = "rvc";
const RVC_FILES: [&str; 2] = ["contentvec.zip", "rmvpe.onnx"];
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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pack {
    Rvc,
    Supertonic,
}

#[derive(Deserialize)]
struct Source {
    url: String,
    revision: String,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug)]
pub struct InstallOffer {
    pub download_bytes: u64,
    pub disk_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstallStage {
    #[default]
    Checking,
    Downloading,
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
    assets: Vec<ModelAsset>,
}

fn valid_hash(digest: &str, len: usize) -> bool {
    digest.len() == len
        && digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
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
        let pinned = if self.path == Path::new("contentvec.zip") {
            source.revision == "v0.1.0"
                && source.url
                    == concat!(
                        "https://github.com/shirohata/rvc-embedders-onnx/releases/download/",
                        "v0.1.0/vc-embedders-0.1.0-rvc-fairseq-base.zip"
                    )
        } else {
            valid_hash(&source.revision, 40)
                && source.url.starts_with("https://huggingface.co/")
                && source
                    .url
                    .contains(&format!("/resolve/{}/", source.revision))
        };
        ensure!(
            pinned && source.bytes > 0 && valid_hash(&source.sha256, 64),
            "Invalid model source in the embedded voice catalog."
        );
        Ok(())
    }
}

#[derive(Deserialize)]
struct ModelCatalog {
    base_url: String,
    revision: String,
    files: Vec<CatalogFile>,
    // Graphs from a different export keep the same local paths and receipt keys.
    #[serde(default)]
    assets: Vec<ModelAsset>,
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
    let assets = catalog
        .files
        .into_iter()
        .map(|file| {
            let url = format!("{}/{}/{}", catalog.base_url, catalog.revision, file.name);
            ModelAsset {
                path: file.name.into(),
                source: Source {
                    url,
                    revision: catalog.revision.clone(),
                    bytes: file.bytes,
                    sha256: file.sha256,
                },
                reuse: None,
            }
        })
        .chain(catalog.assets)
        .collect();
    required_assets(assets, name, required)
}

fn required_assets(
    assets: Vec<ModelAsset>,
    name: &str,
    required: &[&str],
) -> Result<Vec<ModelAsset>> {
    ensure!(
        assets.len() == required.len()
            && required
                .iter()
                .all(|file| { assets.iter().any(|asset| asset.path == Path::new(file)) }),
        "The {name} catalog is missing required model files."
    );
    Ok(assets)
}

fn dictation_sources() -> Result<Vec<ModelAsset>> {
    model_sources(DICTATION_ASSETS, DICTATION, &[super::dictation::MODEL])
}

fn supertonic_sources() -> Result<Vec<ModelAsset>> {
    model_sources(SUPERTONIC_ASSETS, SUPERTONIC, &SUPERTONIC_FILES)
}

fn rvc_sources() -> Result<Vec<ModelAsset>> {
    let catalog: Manifest = serde_json::from_str(ASSETS).context("Invalid embedded RVC catalog")?;
    required_assets(catalog.assets, RVC, &RVC_FILES)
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
    compute: watch::Sender<ComputeStatus>,
}

impl Voice {
    /// `data_dir` is the same app-private directory as the chat database.
    pub fn new(data_dir: PathBuf) -> Self {
        let root = data_dir.join("voice");
        let installed = Installed::load(&root).ok();
        let ready = |key| {
            installed
                .as_ref()
                .is_some_and(|i| i.models(&root, key).is_ok())
        };
        let supertonic = ready(SUPERTONIC);
        let rvc = ready(RVC);
        let dictation = ready(DICTATION);
        Self(Arc::new(Inner {
            root,
            rvc: AtomicBool::new(rvc),
            supertonic: AtomicBool::new(supertonic),
            dictation: AtomicBool::new(dictation),
            install: Mutex::new(()),
            worker: Mutex::new(None),
            dictation_worker: Mutex::new(None),
            compute: watch::Sender::default(),
        }))
    }

    pub(crate) fn subscribe_compute(&self) -> watch::Receiver<ComputeStatus> {
        self.0.compute.subscribe()
    }

    pub fn ready(&self, pack: Pack) -> bool {
        self.0.supertonic.load(Ordering::Acquire)
            && (pack == Pack::Supertonic || self.0.rvc.load(Ordering::Acquire))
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
        let models =
            tokio::task::spawn_blocking(move || Installed::load(&root)?.models(&root, DICTATION))
                .await??;
        let worker = Worker::launch_dictation(&models, cancel, &self.0.compute).await?;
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
        let client = download_client()?;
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
        download.report(InstallStage::Loading, received);
        let (mut speech, mut dictation) = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice installation cancelled."),
            guards = async {
                (self.0.worker.lock().await, self.0.dictation_worker.lock().await)
            } => guards,
        };
        if (plan.supertonic || plan.rvc)
            && let Some((_, worker)) = speech.take()
        {
            worker.shutdown().await;
        }
        if plan.dictation
            && let Some(worker) = dictation.take()
        {
            worker.shutdown().await;
        }
        if plan.supertonic || plan.rvc {
            let config = speech_config(root, &plan.installed, plan.rvc, None)?;
            Worker::launch(&config, &cancel, &self.0.compute)
                .await?
                .shutdown()
                .await;
        }
        let worker = if plan.dictation {
            let models = plan.installed.models(root, DICTATION)?;
            Some(Worker::launch_dictation(&models, &cancel, &self.0.compute).await?)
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
        if plan.supertonic || plan.rvc {
            self.0.supertonic.store(true, Ordering::Release);
        }
        if plan.rvc {
            self.0.rvc.store(true, Ordering::Release);
        }
        self.0
            .compute
            .send_if_modified(|s| s.clear(plan.dictation, plan.supertonic, plan.rvc));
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
        let config = tokio::task::spawn_blocking(move || {
            let installed = Installed::load(&root)?;
            speech_config(&root, &installed, custom.is_some(), custom)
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
        let worker = Worker::launch(&config, cancel, &self.0.compute).await?;
        *cached = Some((config, worker.clone()));
        Ok(worker)
    }
}

fn speech_config(
    root: &Path,
    installed: &Installed,
    rvc: bool,
    custom: Option<(CustomVoice, RvcTuning)>,
) -> Result<WorkerConfig> {
    let models = installed.models(root, SUPERTONIC)?;
    if rvc {
        Ok(WorkerConfig::Rvc {
            assets: installed.models(root, RVC)?,
            models,
            custom,
        })
    } else {
        Ok(WorkerConfig::Supertonic { models })
    }
}

async fn link_model(source: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest.parent().context("Model path must have a parent")?).await?;
    if fs::hard_link(source, dest).await.is_err() {
        fs::copy(source, dest).await?;
    }
    Ok(())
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
    fn contentvec_is_bound_to_the_pinned_release_and_hash() -> Result<()> {
        let mut asset = rvc_sources()?
            .into_iter()
            .find(|file| file.path == Path::new("contentvec.zip"))
            .unwrap();
        asset.validate()?;
        let url = asset.source.url.clone();
        for wrong in [
            url.replace("github.com", "github.com.example.org"),
            url.replace("shirohata", "other"),
            url.replace("v0.1.0", "v0.2.0"),
            url.replace("base.zip", "other.zip"),
        ] {
            asset.source.url = wrong;
            assert!(asset.validate().is_err());
        }
        asset.source.url = url;
        asset.source.sha256.clear();
        assert!(asset.validate().is_err());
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
    fn dictation_reopens_without_python_but_rejects_missing_or_truncated_weights() -> Result<()> {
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
        let reopen = || Voice::new(profile.path().to_owned());
        assert!(reopen().dictation_ready());
        assert!(!reopen().ready(Pack::Supertonic));
        let truncated = models.join(crate::voice::dictation::MODEL);
        std::fs::File::create(&truncated)?;
        assert!(!reopen().dictation_ready());
        std::fs::remove_file(truncated)?;
        assert!(!reopen().dictation_ready());
        Ok(())
    }
}
