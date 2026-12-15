use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Memory {
    pub id: i64,
    pub text: String,
    pub updated_at: i64,
    pub revision: i64,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
struct Contents {
    last_id: i64,
    entries: Vec<Memory>,
}

#[derive(Debug)]
pub(crate) struct MemoryFile(PathBuf);

impl MemoryFile {
    pub(super) fn beside(database: &Path) -> Self {
        Self(database.with_extension("memory.txt"))
    }

    fn load(&self) -> Result<Option<Contents>> {
        let data = match fs::read(&self.0) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("Read {}", self.0.display())),
        };
        serde_json::from_slice(&data)
            .map(Some)
            .with_context(|| format!("Read {}", self.0.display()))
    }

    fn replace(&self, contents: &Contents) -> Result<()> {
        (|| -> Result<()> {
            let parent = self
                .0
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            serde_json::to_writer_pretty(&mut temp, contents)?;
            temp.write_all(b"\n")?;
            temp.as_file().sync_all()?;
            temp.persist(&self.0)?;
            #[cfg(unix)]
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })()
        .with_context(|| format!("Write {}", self.0.display()))
    }

    pub(super) fn migrate(&self, c: &Connection) -> Result<()> {
        let contents = {
            let mut stmt =
                c.prepare("SELECT id, text, updated_at, revision FROM memories ORDER BY id")?;
            let entries = stmt
                .query_map([], |row| {
                    Ok(Memory {
                        id: row.get(0)?,
                        text: row.get(1)?,
                        updated_at: row.get(2)?,
                        revision: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let last_id = c
                .query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name='memories'",
                    [],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            Contents { last_id, entries }
        };
        // The previous attempt can have written the file before committing the schema change.
        if let Some(existing) = self.load()? {
            ensure!(
                existing == contents,
                "{} conflicts with legacy memories",
                self.0.display()
            );
        } else {
            self.replace(&contents)?;
        }
        c.execute_batch("DROP TABLE memory_search; DROP TABLE memories;")?;
        Ok(())
    }

    pub(crate) fn get(&self, id: i64) -> Result<Memory> {
        self.load()?
            .unwrap_or_default()
            .entries
            .into_iter()
            .find(|m| m.id == id)
            .context("This memory no longer exists")
    }

    pub(crate) fn search(&self, query: &str, limit: usize) -> Result<Vec<Memory>> {
        self.find(query, limit, false)
    }

    pub(crate) fn recall(&self, c: &Connection, query: &str, limit: usize) -> Result<Vec<Memory>> {
        let enabled = c.query_row("SELECT memory_enabled FROM settings WHERE id=1", [], |r| {
            r.get(0)
        })?;
        if enabled {
            self.find(query, limit, true)
        } else {
            Ok(Vec::new())
        }
    }

    fn find(&self, query: &str, limit: usize, recall: bool) -> Result<Vec<Memory>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let terms: Vec<_> = query
            .unicode_words()
            .filter(|word| {
                !recall
                    || ![
                        "what", "do", "you", "remember", "about", "me", "the", "from", "your",
                        "with", "this", "and", "for", "my", "to", "of", "a", "in", "is", "i",
                    ]
                    .iter()
                    .any(|stop| word.eq_ignore_ascii_case(stop))
            })
            .map(str::to_lowercase)
            .collect();
        if terms.is_empty() && !recall && !query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut entries: Vec<_> = self
            .load()?
            .unwrap_or_default()
            .entries
            .into_iter()
            .filter_map(|memory| {
                let score = if terms.is_empty() {
                    0
                } else {
                    let text = memory.text.to_lowercase();
                    terms
                        .iter()
                        .filter(|term| {
                            text.unicode_words()
                                .any(|word| word.starts_with(term.as_str()))
                        })
                        .count()
                };
                (recall || score == terms.len()).then_some((score, memory))
            })
            .collect();
        entries.sort_unstable_by_key(|(score, m)| std::cmp::Reverse((*score, m.updated_at, m.id)));
        // Recall falls back to recent entries only when no term matches.
        let matched = entries.first().is_some_and(|(score, _)| *score > 0);
        Ok(entries
            .into_iter()
            .take_while(|(score, _)| !matched || *score > 0)
            .take(limit)
            .map(|(_, memory)| memory)
            .collect())
    }

    // Writers use the profile's worker and SQLite write lock to serialize whole-file updates.
    pub(crate) fn save(&self, text: &str) -> Result<Memory> {
        let (text, key) = normalize(text)?;
        let mut contents = self.load()?.unwrap_or_default();
        if let Some(index) = contents
            .entries
            .iter()
            .position(|m| normalized(&m.text) == key)
        {
            return Ok(contents.entries.swap_remove(index));
        }
        let id = contents
            .last_id
            .checked_add(1)
            .context("Out of memory IDs")?;
        let entry = Memory {
            id,
            text: text.to_owned(),
            updated_at: now()?,
            revision: 1,
        };
        contents.last_id = id;
        contents.entries.push(entry.clone());
        self.replace(&contents)?;
        Ok(entry)
    }

    pub(crate) fn update(&self, id: i64, revision: i64, text: &str) -> Result<()> {
        let (text, key) = normalize(text)?;
        let mut contents = self.load()?.unwrap_or_default();
        let index = contents
            .entries
            .iter()
            .position(|m| m.id == id && m.revision == revision)
            .context("This memory changed or was removed. Review it before editing")?;
        ensure!(
            !contents
                .entries
                .iter()
                .any(|m| m.id != id && normalized(&m.text) == key),
            "That memory is already saved"
        );
        let entry = &mut contents.entries[index];
        entry.text = text.to_owned();
        entry.revision += 1;
        entry.updated_at = now()?.max(entry.updated_at + 1);
        self.replace(&contents)
    }

    pub(crate) fn forget(&self, id: i64, revision: i64) -> Result<()> {
        let mut contents = self.load()?.unwrap_or_default();
        let index = contents
            .entries
            .iter()
            .position(|m| m.id == id && m.revision == revision)
            .context("This memory changed or was removed. Review it before deleting")?;
        contents.entries.swap_remove(index);
        self.replace(&contents)
    }

    pub(crate) fn clear(&self) -> Result<()> {
        if let Some(mut contents) = self.load()?.filter(|file| !file.entries.is_empty()) {
            contents.entries.clear();
            self.replace(&contents)?;
        }
        Ok(())
    }
}

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn normalize(text: &str) -> Result<(&str, String)> {
    let text = text.trim();
    ensure!(!text.is_empty(), "Enter a memory");
    ensure!(
        text.chars().take(1025).count() <= 1024,
        "Keep a memory to 1,024 characters or fewer"
    );
    Ok((text, normalized(text)))
}

fn normalized(text: &str) -> String {
    let mut key = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !key.is_empty() {
            key.push(' ');
        }
        key.extend(word.chars().flat_map(char::to_lowercase));
    }
    key
}
