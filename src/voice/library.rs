use crate::voice::CustomVoice;
use directories::BaseDirs;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(crate) fn model_folder() -> io::Result<PathBuf> {
    BaseDirs::new()
        .map(|dirs| dirs.config_dir().join("kohami").join("RVC model"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No user configuration folder"))
}

pub(crate) fn create_model_folder() -> io::Result<PathBuf> {
    let root = model_folder()?;
    fs::create_dir_all(&root)?;
    canonical_root(&root)?;
    Ok(root)
}

fn canonical_root(root: &Path) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "RVC model must be a local folder, not a link",
        ));
    }
    root.canonicalize()
}

fn inspect_voice(canonical_root: &Path, folder: &Path) -> Option<CustomVoice> {
    let canonical_folder = folder.canonicalize().ok()?;
    if canonical_folder.parent()? != canonical_root
        || canonical_folder.file_name() != folder.file_name()
    {
        return None;
    }

    let (mut model, mut index) = (None, None);
    for entry in fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(ext) = Path::new(&name).extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        let slot = if ext.eq_ignore_ascii_case("pth") {
            &mut model
        } else if ext.eq_ignore_ascii_case("index") {
            &mut index
        } else {
            continue;
        };
        if !entry.file_type().ok()?.is_file() {
            continue;
        }
        let path = entry.path();
        if slot.is_some()
            || path.to_str().is_none()
            || path.canonicalize().ok()?.parent()? != canonical_folder
        {
            return None;
        }
        *slot = Some(path);
    }
    Some(CustomVoice {
        model: model?,
        index,
    })
}

pub(crate) fn discover(root: &Path) -> io::Result<Vec<(String, CustomVoice)>> {
    let canonical = match canonical_root(root) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut voices = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(voice) = inspect_voice(&canonical, &entry.path()) {
            voices.push((name, voice));
        }
    }
    voices.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    Ok(voices)
}

pub(crate) fn resolve(root: &Path, model: &Path) -> Option<CustomVoice> {
    let mut parts = model.strip_prefix(root).ok()?.components();
    let (Some(Component::Normal(folder)), Some(Component::Normal(_)), None) =
        (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let folder = root.join(folder);
    if !fs::symlink_metadata(&folder).ok()?.is_dir() {
        return None;
    }
    let voice = inspect_voice(&canonical_root(root).ok()?, &folder)?;
    (voice.model == model).then_some(voice)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(root: &Path, relative: &[&str]) -> anyhow::Result<()> {
        for file in relative {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, [])?;
        }
        Ok(())
    }

    #[test]
    fn discovers_sorted_voice_folders_without_guessing_ambiguous_files() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("RVC model");
        assert!(discover(&root)?.is_empty());
        assert!(!root.exists());
        files(
            &root,
            &[
                "Zed/Zed.pth",
                "Zed/added_IVF123_Flat_nprobe_1_Zed.index",
                "A voice/checkpoint.PTH",
                "A voice/notes.txt",
                "ggml/ggml-tiny.en.bin",
                "not-a-folder.pth",
                "nested/subdir/nested.pth",
                "duplicate indexes/voice.pth",
                "duplicate indexes/a.index",
                "duplicate indexes/b.INDEX",
                "duplicate models/a.pth",
                "duplicate models/b.pth",
            ],
        )?;
        assert_eq!(
            discover(&root)?,
            vec![
                (
                    "A voice".into(),
                    CustomVoice {
                        model: root.join("A voice/checkpoint.PTH"),
                        index: None,
                    },
                ),
                (
                    "Zed".into(),
                    CustomVoice {
                        model: root.join("Zed/Zed.pth"),
                        index: Some(root.join("Zed/added_IVF123_Flat_nprobe_1_Zed.index")),
                    },
                ),
            ]
        );
        Ok(())
    }

    #[test]
    fn resolves_only_the_selected_checkpoint_and_current_index() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("RVC model");
        files(&root, &["Voice/model.pth", "Voice/old.index"])?;
        let model = root.join("Voice/model.pth");
        fs::rename(
            root.join("Voice/old.index"),
            root.join("Voice/current.index"),
        )?;
        assert_eq!(
            resolve(&root, &model).unwrap().index,
            Some(root.join("Voice/current.index"))
        );
        files(&root, &["Voice/ambiguous.index"])?;
        assert!(resolve(&root, &model).is_none());
        fs::remove_file(root.join("Voice/ambiguous.index"))?;
        fs::remove_file(root.join("Voice/current.index"))?;
        assert_eq!(resolve(&root, &model).unwrap().index, None);
        fs::rename(&model, root.join("Voice/replacement.pth"))?;
        assert!(resolve(&root, &model).is_none());
        files(temp.path(), &["external/external.pth"])?;
        assert!(resolve(&root, &temp.path().join("external/external.pth")).is_none());
        assert!(resolve(&root, &root.join("../external/external.pth")).is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ignores_linked_folders_and_files() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir()?;
        let root = temp.path().join("RVC model");
        files(&root, &["Voice/model.pth"])?;
        files(
            temp.path(),
            &["external/external.pth", "external/external.index"],
        )?;
        let external = temp.path().join("external");
        symlink(&external, root.join("Directory link"))?;
        fs::create_dir(root.join("Model link"))?;
        symlink(
            external.join("external.pth"),
            root.join("Model link/model.pth"),
        )?;
        symlink(
            external.join("external.index"),
            root.join("Voice/model.index"),
        )?;
        assert_eq!(
            discover(&root)?,
            vec![(
                "Voice".into(),
                CustomVoice {
                    model: root.join("Voice/model.pth"),
                    index: None,
                }
            )]
        );
        assert!(resolve(&root, &root.join("Directory link/external.pth")).is_none());
        assert!(resolve(&root, &root.join("Model link/model.pth")).is_none());
        Ok(())
    }
}
