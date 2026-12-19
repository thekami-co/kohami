use std::collections::BTreeMap;

use serde::Serialize;

use super::*;

const RECEIPT: &str = "installed.json";

// One atomic pointer swap activates all verified models together.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct Installed {
    // Preserve previous desktop versions' pointers for rollback, never execute them.
    #[serde(default)]
    runtimes: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    models: BTreeMap<String, InstalledModels>,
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

    fn models_dir(&self, root: &Path, key: &str) -> Result<PathBuf> {
        let version = self.models.get(key).map(|m| m.version.as_str());
        Ok(installed_version(root, key, version)?.join("models"))
    }

    pub(super) fn models(&self, root: &Path, key: &str) -> Result<PathBuf> {
        let models = self.models_dir(root, key)?;
        // A newer desktop's pins are for updates, not for deciding whether a
        // previously tested and installed model is still usable.
        let complete = if key == DICTATION {
            // Old ONNX receipts can be complete but cannot run in the GGUF worker.
            complete_models(&models, &dictation_sources()?)
        } else if let Some(record) = self.models.get(key) {
            // Check only the names this worker consumes, never arbitrary receipt paths.
            let required: &[&str] = match key {
                SUPERTONIC => &SUPERTONIC_FILES,
                RVC => &RVC_FILES,
                _ => bail!("Unknown voice model pack."),
            };
            required.iter().all(|name| {
                record
                    .files
                    .get(Path::new(name))
                    .is_some_and(|pin| pin.bytes > 0 && has_size(&models.join(name), pin.bytes))
            })
        } else {
            match key {
                SUPERTONIC => complete_models(&models, &supertonic_sources()?),
                RVC => complete_models(&models, &rvc_sources()?),
                _ => bail!("Unknown voice model pack."),
            }
        };
        ensure!(
            complete,
            "Some voice model files are missing or incomplete. Reinstall voice in Settings."
        );
        Ok(models)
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
    pub(super) models: Vec<(&'static str, Vec<ModelAsset>)>,
    pub(super) rvc: bool,
    pub(super) dictation: bool,
    pub(super) supertonic: bool,
}

impl Plan {
    pub(super) fn prepare(root: &Path, target: Target, cancel: &CancellationToken) -> Result<Self> {
        let update = target == Target::Update;
        let mut plan = Self {
            installed: Installed::load(root)?,
            ..Self::default()
        };
        let selected = |key: &str| {
            update
                && (plan.installed.models.contains_key(key)
                    || plan.installed.runtimes.contains_key(key)
                    || root.join(key).is_file())
        };
        let dictation = target == Target::Dictation || selected(DICTATION);
        let rvc = target == Target::Speech(Pack::Rvc)
            || selected(RVC)
            || selected("rvc-amd")
            || selected("rvc-nvidia");
        let supertonic = rvc || target == Target::Speech(Pack::Supertonic) || selected(SUPERTONIC);
        if dictation {
            plan.dictation = plan.models(root, DICTATION, dictation_sources()?, update, cancel)?;
        }
        if supertonic {
            // A direct repair replaces its own files, not an intact shared dependency.
            let reuse = update || (rvc && plan.installed.models.contains_key(SUPERTONIC));
            plan.supertonic =
                plan.models(root, SUPERTONIC, supertonic_sources()?, reuse, cancel)?;
        }
        if rvc {
            plan.rvc = plan.models(root, RVC, rvc_sources()?, update, cancel)? || plan.supertonic;
        }
        Ok(plan)
    }

    fn models(
        &mut self,
        root: &Path,
        key: &'static str,
        mut files: Vec<ModelAsset>,
        reuse: bool,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        // A dependency may be new, or its previous version may have been removed.
        // Either way there's nothing to reuse; stage a complete replacement.
        let previous = if reuse {
            self.installed.models_dir(root, key).ok()
        } else {
            None
        };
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
        self.models
            .iter()
            .flat_map(|(_, files)| files)
            .filter(|file| file.reuse.is_none())
            .map(|file| file.source.bytes)
            .sum()
    }

    pub(super) fn offer(self) -> InstallOffer {
        let download_bytes = self.bytes();
        let models = self
            .models
            .iter()
            .flat_map(|(_, files)| files)
            .map(|file| file.source.bytes)
            .sum::<u64>();
        InstallOffer {
            download_bytes,
            disk_bytes: download_bytes + models,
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
            },
            reuse: None,
        }
    }

    fn stage_models(
        root: &Path,
        installed: &mut Installed,
        key: &str,
        files: Vec<ModelAsset>,
    ) -> Result<()> {
        let version = root.join("versions").join(key);
        for asset in &files {
            let path = version.join("models").join(&asset.path);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::File::create(path)?.set_len(asset.source.bytes)?;
        }
        installed.set_models(key, &version, files)
    }

    #[test]
    fn fresh_input_and_output_offers_exclude_conversion() -> Result<()> {
        let profile = tempfile::tempdir()?;
        for (target, key) in [
            (Target::Dictation, DICTATION),
            (Target::Speech(Pack::Supertonic), SUPERTONIC),
        ] {
            let plan = Plan::prepare(profile.path(), target, &CancellationToken::new())?;
            assert!(!plan.rvc);
            assert!(
                matches!(plan.models.as_slice(), [(pack, files)] if *pack == key && files.iter().all(|f| !RVC_FILES.iter().any(|name| f.path == Path::new(name))))
            );
        }
        Ok(())
    }

    #[test]
    fn rvc_shares_supertonic_and_repairs_a_missing_base_version() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let reopen = || Voice::new(profile.path().to_owned());
        let both = reopen().offer(Pack::Rvc)?.download_bytes;
        let base = reopen().offer(Pack::Supertonic)?.download_bytes;
        let assets = rvc_sources()?.iter().map(|a| a.source.bytes).sum::<u64>();
        assert_eq!(assets, 416_869_826);
        assert_eq!(both, base + assets);

        let cancel = CancellationToken::new();
        let mut installed = Installed::default();
        stage_models(&root, &mut installed, SUPERTONIC, supertonic_sources()?)?;
        installed.publish(&root, vec![], &cancel)?;
        assert!(reopen().ready(Pack::Supertonic));
        assert!(!reopen().ready(Pack::Rvc));
        assert_eq!(reopen().offer(Pack::Rvc)?.download_bytes, assets);
        assert_eq!(reopen().update_offer()?, None);

        let mut installed = Installed::load(&root)?;
        stage_models(&root, &mut installed, RVC, rvc_sources()?)?;
        installed.publish(&root, vec![], &cancel)?;
        assert!(reopen().ready(Pack::Rvc));
        assert_eq!(reopen().update_offer()?, None);
        std::fs::remove_dir_all(root.join("versions").join(SUPERTONIC))?;
        assert!(!reopen().ready(Pack::Rvc));
        let plan = Plan::prepare(&root, Target::Update, &cancel)?;
        assert!(plan.rvc && plan.supertonic);
        assert_eq!(plan.bytes(), base);
        Ok(())
    }

    #[test]
    fn compact_speech_update_reuses_the_voice_style_and_never_adds_rvc() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let cancel = CancellationToken::new();
        let mut installed = Installed::default();
        let mut previous = supertonic_sources()?;
        let mut changed = 0;
        for (file, size) in [
            ("onnx/vector_estimator.onnx", 256_534_781),
            ("onnx/vocoder.onnx", 101_424_195),
        ] {
            let asset = previous
                .iter_mut()
                .find(|a| a.path == Path::new(file))
                .unwrap();
            changed += asset.source.bytes;
            asset.source.bytes = size;
            asset.source.sha256 = "a".repeat(64);
        }
        stage_models(&root, &mut installed, SUPERTONIC, previous)?;
        installed.publish(&root, vec![], &cancel)?;
        let voice = Voice::new(profile.path().to_owned());
        assert!(voice.ready(Pack::Supertonic));
        assert!(!voice.ready(Pack::Rvc));
        assert!(voice.offer(Pack::Supertonic)?.download_bytes < 150_000_000);
        let plan = Plan::prepare(&root, Target::Update, &cancel)?;
        assert!(plan.supertonic && !plan.rvc && !plan.dictation);
        assert_eq!(plan.bytes(), changed);
        Ok(())
    }

    #[test]
    fn legacy_rvc_updates_once_and_preserves_previous_pointers() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let cancel = CancellationToken::new();
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("rvc-amd"), "old-amd\n")?;
        let reopen = || Voice::new(profile.path().to_owned());
        let both = reopen().offer(Pack::Rvc)?.download_bytes;
        assert_eq!(reopen().update_offer()?, Some(both));
        std::fs::remove_file(root.join("rvc-amd"))?;
        let mut installed = Installed::default();
        let old = serde_json::json!({"version": "old-nvidia", "fingerprint": "old"});
        installed.runtimes.insert("rvc-nvidia".into(), old.clone());
        stage_models(
            &root,
            &mut installed,
            "rvc-nvidia",
            vec![asset("rmvpe.pt", b"old")],
        )?;
        installed.publish(&root, vec![], &cancel)?;
        assert!(!reopen().ready(Pack::Rvc));
        let mut plan = Plan::prepare(&root, Target::Update, &cancel)?;
        assert_eq!(plan.bytes(), both);
        for (key, files) in plan.models {
            stage_models(&root, &mut plan.installed, key, files)?;
        }
        plan.installed.publish(&root, vec![], &cancel)?;
        assert!(reopen().ready(Pack::Rvc));
        assert_eq!(reopen().update_offer()?, None);
        let installed = Installed::load(&root)?;
        assert_eq!(installed.runtimes["rvc-nvidia"], old);
        let previous = installed.models_dir(&root, "rvc-nvidia")?;
        assert!(previous.join("rmvpe.pt").is_file());
        Ok(())
    }

    #[test]
    fn onnx_installation_gets_a_model_only_update() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path().join("voice");
        let version = root.join("versions/old");
        std::fs::create_dir_all(version.join("models"))?;
        std::fs::write(version.join("models/encoder.onnx"), b"old")?;
        let mut installed = Installed::default();
        installed.set_models(DICTATION, &version, vec![asset("encoder.onnx", b"old")])?;
        let cancel = CancellationToken::new();
        installed.publish(&root, vec![], &cancel)?;
        let voice = Voice::new(profile.path().to_owned());
        assert!(!voice.dictation_ready());
        let offer = voice.dictation_offer()?;
        assert!(offer.download_bytes < 600_000_000);
        assert_eq!(voice.update_offer()?, Some(offer.download_bytes));
        Ok(())
    }

    #[test]
    fn model_only_update_reuses_unchanged_files_even_without_a_download_cache() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let root = profile.path();
        let key = RVC;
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
        std::fs::write(original.join("models/data"), b"old")?;
        let cancel = CancellationToken::new();
        let mut installed = Installed::default();
        for key in [SUPERTONIC, RVC] {
            installed.set_models(key, &original, vec![asset("data", b"old")])?;
        }
        installed.publish(root, vec![], &cancel)?;

        let mut replacement = Installed::load(root)?;
        let assets = tempfile::tempdir_in(&versions)?;
        let models = tempfile::tempdir_in(&versions)?;
        replacement.set_models(RVC, assets.path(), vec![asset("data", b"newer")])?;
        replacement.set_models(SUPERTONIC, models.path(), vec![asset("data", b"newer")])?;
        cancel.cancel();
        assert!(
            replacement
                .publish(root, vec![assets, models], &cancel)
                .is_err()
        );
        let current = Installed::load(root)?;
        for key in [SUPERTONIC, RVC] {
            assert_eq!(
                std::fs::read(current.models_dir(root, key)?.join("data"))?,
                b"old"
            );
        }
        Ok(())
    }
}
