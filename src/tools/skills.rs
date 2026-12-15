use std::{
    io::{self, Read},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use cap_fs_ext::DirExt;
use cap_std::{ambient_authority, fs::Dir};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use super::files::{allowed_name, blocked_metadata, open_dir, open_regular};

const MAX_SKILL_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillIssue {
    pub folder: String,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct SkillCatalog {
    root: Option<Dir>,
    entries: Vec<SkillEntry>,
    issues: Vec<SkillIssue>,
}

impl SkillCatalog {
    pub fn discover() -> Result<Self> {
        let home = BaseDirs::new().context("Cannot find your home folder")?;
        Self::scan(&home.home_dir().join(".agents").join("skills"))
    }

    pub fn scan(root: &Path) -> Result<Self> {
        let opened = match (
            root.parent().filter(|path| !path.as_os_str().is_empty()),
            root.file_name(),
        ) {
            (Some(parent), Some(name)) => Dir::open_ambient_dir(parent, ambient_authority())
                .and_then(|dir| dir.open_dir_nofollow(name)),
            _ => Dir::open_ambient_dir(root, ambient_authority()),
        };
        let root = match opened {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).context("Cannot open the skills folder"),
        };
        ensure!(
            !blocked_metadata(&root.dir_metadata()?),
            "Skills folder cannot be a hidden entry or a link"
        );
        let mut entries = Vec::new();
        let mut issues = Vec::new();
        for entry in root.entries()? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    issues.push(SkillIssue {
                        folder: "Skills folder".into(),
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                issues.push(SkillIssue {
                    folder: name.to_string_lossy().into_owned(),
                    message: "Folder name is not UTF-8".into(),
                });
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            match entry.file_type() {
                Ok(ty) if !ty.is_dir() && !ty.is_symlink() => continue,
                Ok(_) => {}
                Err(error) => {
                    issues.push(SkillIssue {
                        folder: name.into(),
                        message: error.to_string(),
                    });
                    continue;
                }
            }
            match read_skill(&root, name) {
                Ok((entry, _, _)) => entries.push(entry),
                Err(error) => issues.push(SkillIssue {
                    folder: name.into(),
                    message: format!("{error:#}"),
                }),
            }
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        entries.dedup_by(|entry, previous| {
            if entry.name != previous.name {
                return false;
            }
            issues.push(SkillIssue {
                folder: entry.name.clone(),
                message: "Duplicate skill name".into(),
            });
            true
        });
        issues.sort_unstable_by(|a, b| a.folder.cmp(&b.folder));
        Ok(Self {
            root: Some(root),
            entries,
            issues,
        })
    }

    pub fn entries(&self) -> &[SkillEntry] {
        &self.entries
    }
    pub fn issues(&self) -> &[SkillIssue] {
        &self.issues
    }

    /// Return instructions only for an exact current catalog name, regardless of model capability.
    pub fn load(&self, name: &str) -> Result<String> {
        let index = self
            .entries
            .binary_search_by(|entry| entry.name.as_str().cmp(name))
            .map_err(|_| {
                anyhow::anyhow!("Skill not in the catalog. Refresh Skills and try again.")
            })?;
        let root = self
            .root
            .as_ref()
            .context("Skills folder is unavailable. Refresh Skills and try again.")?;
        let (entry, mut document, body) = read_skill(root, name)
            .context("Could not load skill. Refresh Skills and try again.")?;
        ensure!(
            entry == self.entries[index],
            "Skill metadata changed. Refresh Skills and try again."
        );
        if body != 0 {
            document.drain(..body);
        }
        Ok(document)
    }

    /// A bounded JSON catalog for model context. Descriptions are untrusted data.
    pub fn prompt_catalog(&self, max_bytes: usize) -> String {
        if self.entries.is_empty() || max_bytes < 2 {
            return String::new();
        }
        let mut output = String::from("[");
        for entry in &self.entries {
            let serialized =
                serde_json::to_string(entry).expect("a string-only catalog entry is serializable");
            let separator = usize::from(output.len() > 1);
            if serialized.len() + separator + 1 > max_bytes - output.len() {
                break;
            }
            if separator != 0 {
                output.push(',');
            }
            output.push_str(&serialized);
        }
        output.push(']');
        output
    }
}

fn read_skill(root: &Dir, name: &str) -> Result<(SkillEntry, String, usize)> {
    ensure!(
        allowed_name(name) && valid_name(name),
        "Invalid skill folder name"
    );
    let dir =
        open_dir(root, &[name]).context("Cannot open skill folder (links are not followed)")?;
    let (file, meta) = open_regular(&dir, "SKILL.md")
        .context("Cannot open SKILL.md")?
        .context("Missing SKILL.md")?;
    ensure!(
        meta.len() <= MAX_SKILL_BYTES as u64,
        "SKILL.md is larger than 128 KiB"
    );
    let mut document = String::new();
    file.take(MAX_SKILL_BYTES as u64 + 1)
        .read_to_string(&mut document)
        .context("SKILL.md is not readable UTF-8")?;
    ensure!(
        document.len() <= MAX_SKILL_BYTES,
        "SKILL.md is larger than 128 KiB"
    );
    let (entry, body) = front_matter(&document)?;
    ensure!(entry.name == name, "Skill name must match its folder name");
    Ok((entry, document, body))
}

fn front_matter(document: &str) -> Result<(SkillEntry, usize)> {
    let mut lines = document.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    ensure!(
        first
            .trim_end_matches(['\r', '\n'])
            .trim_start_matches('\u{feff}')
            == "---",
        "Missing YAML front matter"
    );
    let mut offset = first.len();
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            // Do not surface YAML parser output, which can quote local content.
            let entry: SkillEntry =
                serde_yaml::from_str(&document[first.len()..offset]).map_err(|_| {
                    anyhow::anyhow!("Invalid YAML: name and description must be strings")
                })?;
            ensure!(valid_name(&entry.name), "Invalid skill name");
            ensure!(
                !entry.description.trim().is_empty()
                    && entry.description.chars().count() <= 1024
                    && !entry
                        .description
                        .chars()
                        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')),
                "Skill description must be 1–1024 characters of text"
            );
            return Ok((entry, offset + line.len()));
        }
        offset += line.len();
    }
    anyhow::bail!("Incomplete YAML front matter")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn catalog_skips_invalid_entries_and_loads_only_exact_match() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("skills");
        assert!(SkillCatalog::scan(&root)?.entries().is_empty());
        fs::create_dir_all(root.join("valid"))?;
        fs::create_dir(root.join("wrong-name"))?;
        fs::create_dir(root.join("bad-yaml"))?;
        fs::create_dir(root.join("large"))?;
        fs::write(
            root.join("valid/SKILL.md"),
            "---\r\nname: valid\r\ndescription: >-\r\n  Curl-free local notes\r\nallowed-tools: Bash\r\n---\r\n# Instructions\r\n",
        )?;
        fs::write(
            root.join("wrong-name/SKILL.md"),
            "---\nname: valid\ndescription: Imitation\n---\n",
        )?;
        fs::write(
            root.join("bad-yaml/SKILL.md"),
            "---\nname: bad-yaml\ndescription: [malformed\n---\n",
        )?;
        fs::write(root.join("large/SKILL.md"), vec![b'a'; MAX_SKILL_BYTES + 1])?;
        let catalog = SkillCatalog::scan(&root)?;
        assert_eq!(catalog.entries()[0].description, "Curl-free local notes");
        assert_eq!(catalog.issues().len(), 3);
        assert_eq!(catalog.load("valid")?, "# Instructions\r\n");
        assert!(catalog.load("VALID").is_err());
        assert!(catalog.load("../valid").is_err());
        assert_eq!(catalog.prompt_catalog(2), "[]");
        assert!(!catalog.prompt_catalog(512).contains("allowed-tools"));
        fs::remove_file(root.join("valid/SKILL.md"))?;
        assert!(catalog.load("valid").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn escaping_skill_is_not_discovered() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        fs::write(
            outside.path().join("SKILL.md"),
            "---\nname: escape\ndescription: Escaping\n---\n",
        )?;
        symlink(outside.path(), temp.path().join("escape"))?;
        let catalog = SkillCatalog::scan(temp.path())?;
        assert!(catalog.entries().is_empty());
        assert_eq!(catalog.issues()[0].folder, "escape");
        Ok(())
    }
}
