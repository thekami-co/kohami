use std::collections::BTreeMap;

use serde::Serialize;

use super::*;

const RECEIPT: &str = "installed.json";

// One atomic pointer swap covers both users of the shared runtime. RVC models
// and its multi-GB runtime can independently refer to different versions.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct Installed {
    runtimes: BTreeMap<String, InstalledRuntime>,
    models: BTreeMap<String, InstalledModels>,
}

#[derive(Deserialize, Serialize)]
struct InstalledRuntime {
    version: String,
    fingerprint: String,
}

#[derive(Deserialize, Serialize)]
struct InstalledModels {
    version: String,
    files: BTreeMap<PathBuf, Pin>,
}

#[derive(Deserialize, Serialize)]
struct Pin {
    bytes: u64,
    sha256: String,
}

impl Installed {
    pub(super) fn load(root: &Path) -> Result<Self> {
        match std::fs::read(root.join(RECEIPT)) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("Invalid voice installation record")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn runtime(&self, root: &Path, key: &str) -> Result<PathBuf> {
        let version = self.runtimes.get(key).map(|r| r.version.as_str());
        Ok(installed_version(root, key, version)?.join("runtime"))
    }

    fn models_dir(&self, root: &Path, key: &str) -> Result<PathBuf> {
        let version = self.models.get(key).map(|m| m.version.as_str());
        Ok(installed_version(root, key, version)?.join("models"))
    }

    pub(super) fn models(&self, root: &Path, key: &str) -> Result<PathBuf> {
        let models = self.models_dir(root, key)?;
        // A newer desktop's pins are for updates, not for deciding whether a
        // previously tested and installed model is still usable.
        let complete = if let Some(record) = self.models.get(key) {
            !record.files.is_empty()
                && record.files.iter().all(|(name, pin)| {
                    archive::safe_relative(name) && has_size(&models.join(name), pin.bytes)
                })
        } else {
            match key {
                DICTATION => complete_models(&models, &dictation_sources()?),
                SUPERTONIC => complete_models(&models, &supertonic_sources()?),
                _ => models.is_dir(),
            }
        };
        ensure!(
            complete,
            "Some voice model files are missing or incomplete. Reinstall voice in Settings."
        );
        Ok(models)
    }

    pub(super) fn set_runtime(&mut self, key: &str, dir: &Path, fingerprint: String) -> Result<()> {
        self.runtimes.insert(
            key.into(),
            InstalledRuntime {
                version: version_name(dir)?,
                fingerprint,
            },
        );
        Ok(())
    }

    pub(super) fn set_models(
        &mut self,
        key: &str,
        dir: &Path,
        files: Vec<ModelAsset>,
    ) -> Result<()> {
        let files = files
            .into_iter()
            .map(|asset| {
                let pin = Pin {
                    bytes: asset.source.bytes,
                    sha256: asset.source.sha256,
                };
                (asset.path, pin)
            })
            .collect();
        self.models.insert(
            key.into(),
            InstalledModels {
                version: version_name(dir)?,
                files,
            },
        );
        Ok(())
    }

    pub(super) fn publish(
        self,
        root: &Path,
        stages: Vec<tempfile::TempDir>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut pointer = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut pointer, &self)?;
        pointer.as_file().sync_all()?;
        check_cancel(cancel)?;
        pointer
            .persist(root.join(RECEIPT))
            .context("Could not activate this voice installation")?;
        for stage in stages {
            let _ = stage.keep();
        }
        Ok(())
    }
}

fn version_name(dir: &Path) -> Result<String> {
    Ok(dir
        .file_name()
        .and_then(|name| name.to_str())
        .context("Voice stage has no directory name")?
        .to_owned())
}

fn installed_version(root: &Path, key: &str, version: Option<&str>) -> Result<PathBuf> {
    // Existing installations have one plain-text pointer per pack. Keep them
    // usable until the first successful update adopts them into the receipt.
    let legacy;
    let version = match version {
        Some(version) => version,
        None => {
            legacy =
                std::fs::read_to_string(root.join(key)).context("Install voice in Settings.")?;
            legacy.trim()
        }
    };
    let version = Path::new(version);
    ensure!(
        matches!(version.components().next(), Some(Component::Normal(_)))
            && version.components().count() == 1,
        "Voice installation entry is invalid. Repair voice."
    );
    std::fs::canonicalize(root.join("versions").join(version))
        .context("Could not find the voice installation directory")
}

fn has_size(path: &Path, size: u64) -> bool {
    path.metadata()
        .is_ok_and(|file| file.is_file() && file.len() == size)
}

fn complete_models(models: &Path, sources: &[ModelAsset]) -> bool {
    sources
        .iter()
        .all(|asset| has_size(&models.join(&asset.path), asset.source.bytes))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Dictation,
    Speech(Pack),
    Update,
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) installed: Installed,
    pub(super) runtimes: Vec<(&'static str, Runtime)>,
    pub(super) models: Vec<(&'static str, Vec<ModelAsset>)>,
    pub(super) rvc: Option<Backend>,
    pub(super) dictation: bool,
    pub(super) supertonic: bool,
}

impl Plan {
    pub(super) fn prepare(root: &Path, target: Target, cancel: &CancellationToken) -> Result<Self> {
        let catalog = serde_json::from_str(ASSETS).context("Invalid embedded voice catalog")?;
        let release = crate::updates::release_source();
        Self::resolve(root, target, catalog, release, cancel)
    }

    fn resolve(
        root: &Path,
        target: Target,
        catalog: Manifest,
        release: Option<(&str, &str)>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let update = target == Target::Update;
        if update && catalog.shared_runtimes.is_empty() && catalog.runtime_packs.is_empty() {
            return Ok(Self::default());
        }
        let mut plan = Self {
            installed: Installed::load(root)?,
            ..Self::default()
        };
        let selected = |key: &str| {
            update && (plan.installed.models.contains_key(key) || root.join(key).is_file())
        };
        let dictation = target == Target::Dictation || selected(DICTATION);
        let supertonic = target == Target::Speech(Pack::Supertonic) || selected(SUPERTONIC);
        let backend = if target == Target::Speech(Pack::Rvc) {
            Some(Backend::detect()?)
        } else if selected(Backend::Nvidia.install_key()) || selected(Backend::Amd.install_key()) {
            Backend::detect().ok().filter(|b| selected(b.install_key()))
        } else {
            None
        };
        if dictation || supertonic {
            let mut shared_changed = false;
            if update || shared_runtime(root, &plan.installed).is_err() {
                let runtime = catalog
                    .shared_runtimes
                    .into_iter()
                    .find(Runtime::native)
                    .context(
                        "Voice isn’t available in this build. Install the latest Kohami release.",
                    )?;
                shared_changed = plan.runtime(SHARED, runtime, None, update, release)?;
            }
            if dictation {
                plan.dictation =
                    plan.models(root, DICTATION, dictation_sources()?, update, cancel)?
                        || shared_changed;
            }
            if supertonic {
                plan.supertonic =
                    plan.models(root, SUPERTONIC, supertonic_sources()?, update, cancel)?
                        || shared_changed;
            }
        }
        if let Some(backend) = backend {
            let key = backend.install_key();
            let record = catalog
                .runtime_packs
                .into_iter()
                .find(|r| r.pack == Pack::Rvc && r.backend == backend && r.runtime.native())
                .context("No verified RVC runtime is available for this GPU and platform.")?;
            let changed = plan.runtime(key, record.runtime, Some(backend), update, release)?;
            if plan.models(root, key, catalog.assets, update, cancel)? || changed {
                plan.rvc = Some(backend);
            }
        }
        Ok(plan)
    }

    fn runtime(
        &mut self,
        key: &'static str,
        runtime: Runtime,
        backend: Option<Backend>,
        update: bool,
        release: Option<(&str, &str)>,
    ) -> Result<bool> {
        let (repo, tag) = release.context("Missing voice release information.")?;
        runtime.validate(backend, repo, tag)?;
        if update
            && self
                .installed
                .runtimes
                .get(key)
                .is_some_and(|installed| installed.fingerprint == runtime.fingerprint)
        {
            return Ok(false);
        }
        self.runtimes.push((key, runtime));
        Ok(true)
    }

    fn models(
        &mut self,
        root: &Path,
        key: &'static str,
        mut files: Vec<ModelAsset>,
        update: bool,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let previous = update
            .then(|| self.installed.models_dir(root, key))
            .transpose()?;
        let record = self.installed.models.get(key);
        for file in &mut files {
            file.validate()?;
            let Some(dir) = &previous else { continue };
            let path = dir.join(&file.path);
            let source = &file.source;
            let reuse = match record {
                Some(record) => record.files.get(&file.path).is_some_and(|pin| {
                    pin.sha256 == source.sha256
                        && pin.bytes == source.bytes
                        && has_size(&path, pin.bytes)
                }),
                // Only legacy profiles lack per-file pins. Never guess by size:
                // weights can change without changing their length.
                None => verified(&path, source.bytes, &source.sha256, cancel)?,
            };
            if reuse {
                file.reuse = Some(path);
            }
        }
        if let Some(dir) = previous
            && files.iter().all(|file| file.reuse.is_some())
        {
            if record.is_none() {
                self.installed.set_models(
                    key,
                    dir.parent().context("Invalid model directory")?,
                    files,
                )?;
            }
            return Ok(false);
        }
        self.models.push((key, files));
        Ok(true)
    }

    pub(super) fn bytes(&self) -> u64 {
        let archives = self.runtimes.iter().flat_map(|(_, r)| &r.parts);
        let models = self.models.iter().flat_map(|(_, files)| {
            files
                .iter()
                .filter(|f| f.reuse.is_none())
                .map(|f| &f.source)
        });
        archives.chain(models).map(|s| s.bytes).sum()
    }

    pub(super) fn offer(self) -> InstallOffer {
        let download_bytes = self.bytes();
        let archives = self
            .runtimes
            .iter()
            .map(|(_, r)| r.unpacked_bytes)
            .sum::<u64>();
        let models = self
            .models
            .iter()
            .flat_map(|(_, files)| files)
            .map(|f| f.source.bytes)
            .sum::<u64>();
        let sources = self
            .runtimes
            .into_iter()
            .flat_map(|(_, r)| r.parts)
            .chain(
                self.models
                    .into_iter()
                    .flat_map(|(_, files)| files.into_iter().map(|f| f.source)),
            )
            .collect();
        InstallOffer {
            download_bytes,
            disk_bytes: download_bytes + archives + models,
            sources,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, data: &[u8]) -> ModelAsset {
        let revision = "f".repeat(40);
        ModelAsset {
            path: name.into(),
            source: Source {
                url: format!("https://huggingface.co/team/model/resolve/{revision}/{name}"),
                revision,
                bytes: data.len() as u64,
                sha256: format!("{:x}", Sha256::digest(data)),
                license: "test".into(),
            },
            reuse: None,
        }
    }

    #[test]
    fn changed_runtime_is_counted_once_and_desktop_rebuild_is_free() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path();
        let version = root.join("versions/active");
        std::fs::create_dir_all(version.join("runtime"))?;
        let mut installed = Installed::default();
        installed.set_runtime(SHARED, &version, "a".repeat(64))?;
        for (key, files) in [
            (SUPERTONIC, supertonic_sources()?),
            (DICTATION, dictation_sources()?),
        ] {
            for asset in &files {
                let path = version.join("models").join(&asset.path);
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::File::create(path)?.set_len(asset.source.bytes)?;
            }
            installed.set_models(key, &version, files)?;
        }
        let cancel = CancellationToken::new();
        installed.publish(root, vec![], &cancel)?;
        let check = |fingerprint| {
            let os = std::env::consts::OS;
            let arch = std::env::consts::ARCH;
            let runtime = Runtime {
                os: os.into(),
                arch: arch.into(),
                fingerprint,
                unpacked_bytes: 100,
                parts: vec![Source {
                    url: format!(
                        "https://github.com/team/app/releases/download/v2.0.0/kohami-voice-shared-{os}-{arch}.zip"
                    ),
                    revision: "b".repeat(40),
                    bytes: 20,
                    sha256: "c".repeat(64),
                    license: "test".into(),
                }],
            };
            let manifest = Manifest {
                runtime_packs: vec![],
                shared_runtimes: vec![runtime],
                assets: vec![],
            };
            Plan::resolve(
                root,
                Target::Update,
                manifest,
                Some(("team/app", "v2.0.0")),
                &cancel,
            )
        };
        assert_eq!(check("a".repeat(64))?.bytes(), 0);
        let plan = check("d".repeat(64))?;
        assert_eq!(plan.bytes(), 20);
        assert!(plan.dictation && plan.supertonic);
        assert!(plan.models.is_empty());
        Ok(())
    }

    #[test]
    fn model_only_update_reuses_unchanged_files_even_without_a_download_cache() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path();
        let key = Backend::Amd.install_key();
        let version = root.join("versions/original");
        let models = version.join("models");
        std::fs::create_dir_all(&models)?;
        std::fs::write(models.join("data"), b"unchanged")?;
        std::fs::write(models.join("config"), b"old")?;
        std::fs::write(root.join(key), "original\n")?;
        let cancel = CancellationToken::new();
        let mut plan = Plan::default();
        let old = vec![asset("data", b"unchanged"), asset("config", b"old")];
        assert!(!plan.models(root, key, old, true, &cancel)?);
        plan.installed.publish(root, vec![], &cancel)?;
        for installed in [Installed::default(), Installed::load(root)?] {
            let mut plan = Plan {
                installed,
                ..Plan::default()
            };
            let files = vec![asset("data", b"unchanged"), asset("config", b"new")];
            assert!(plan.models(root, key, files, true, &cancel)?);
            assert_eq!(plan.bytes(), 3);
            let data = plan.models[0].1[0].reuse.as_ref().unwrap();
            assert_eq!(std::fs::read(data)?, b"unchanged");
            assert!(plan.models[0].1[1].reuse.is_none());
        }
        Ok(())
    }

    #[test]
    fn cancellation_before_activation_retains_both_previous_versions() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path();
        let versions = root.join("versions");
        let original = versions.join("old");
        std::fs::create_dir_all(original.join("models"))?;
        std::fs::create_dir_all(original.join("runtime"))?;
        std::fs::write(original.join("models/data"), b"old")?;
        let cancel = CancellationToken::new();
        let mut installed = Installed::default();
        installed.set_runtime(SHARED, &original, "a".repeat(64))?;
        installed.set_models(SUPERTONIC, &original, vec![asset("data", b"old")])?;
        installed.publish(root, vec![], &cancel)?;

        let mut replacement = Installed::load(root)?;
        let runtime = tempfile::tempdir_in(&versions)?;
        let models = tempfile::tempdir_in(&versions)?;
        replacement.set_runtime(SHARED, runtime.path(), "b".repeat(64))?;
        replacement.set_models(SUPERTONIC, models.path(), vec![asset("data", b"newer")])?;
        cancel.cancel();
        assert!(
            replacement
                .publish(root, vec![runtime, models], &cancel)
                .is_err()
        );
        let current = Installed::load(root)?;
        assert_eq!(
            current.runtime(root, SHARED)?,
            original.canonicalize()?.join("runtime")
        );
        assert_eq!(
            std::fs::read(current.models(root, SUPERTONIC)?.join("data"))?,
            b"old"
        );
        Ok(())
    }
}
