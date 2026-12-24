use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, File, Metadata, OpenOptions, Permissions},
};
use sha2::{Digest, Sha256};
use similar::TextDiff;
use uuid::Uuid;

use super::clip_utf8;

const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
const MAX_RESULTS: usize = 100;
const MAX_SCAN_ENTRIES: usize = 10_000;
const MAX_SCAN_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 64;

#[derive(Clone)]
pub struct FileGrant(Arc<Grant>);

struct Grant {
    page_id: i64,
    root: Dir,
    path: PathBuf,
    revoked: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBinding {
    pub page_id: i64,
    pub turn_id: u64,
    pub call_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    Create,
    Replace,
    Move,
    Delete,
    CreateFolder,
}

pub struct WriteReview {
    pub path: String,
    pub kind: WriteKind,
    pub diff: String,
}

/// Exact proposed bytes and target state, consumed after approval.
pub struct PendingWrite {
    grant: Arc<Grant>,
    binding: WriteBinding,
    path: String,
    parent: Identity,
    prior: Option<Fingerprint>,
    content: String,
}

#[derive(Debug, Default)]
pub struct FileOutput {
    pub text: String,
    pub truncated: bool,
}

impl FileOutput {
    fn push_line(&mut self, line: &str) -> bool {
        if line.len() + 1 > MAX_OUTPUT_BYTES - self.text.len() {
            self.truncated = true;
            return false;
        }
        self.text.push_str(line);
        self.text.push('\n');
        true
    }
}

impl FileGrant {
    /// `path` is the absolute path selected in the native folder picker, not model input.
    pub fn open(page_id: i64, path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "Choose an absolute folder path");
        let root = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => {
                Dir::open_ambient_dir(parent, ambient_authority())?.open_dir_nofollow(name)?
            }
            _ => Dir::open_ambient_dir(path, ambient_authority())?,
        };
        ensure!(
            !blocked_metadata(&root.dir_metadata()?),
            "Choose a folder that is not hidden or a link"
        );
        Ok(Self(Arc::new(Grant {
            page_id,
            root,
            path: path.to_owned(),
            revoked: AtomicBool::new(false),
        })))
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Removing or changing the chosen folder invalidates the grant and every clone.
    pub fn revoke(&self) {
        self.0.revoked.store(true, Ordering::Release);
    }

    fn active(&self) -> Result<()> {
        ensure!(
            !self.0.revoked.load(Ordering::Acquire),
            "Folder access was removed"
        );
        Ok(())
    }

    pub fn read_file(&self, path: &str) -> Result<FileOutput> {
        self.active()?;
        let parts = relative_parts(path)?;
        let (name, parents) = parts.split_last().context("Choose a file path")?;
        let parent = open_dir(&self.0.root, parents)?;
        let (mut text, _) = read_text(&parent, name)?.context("File no longer exists")?;
        let len = clip_utf8(&text, MAX_OUTPUT_BYTES).len();
        let truncated = len < text.len();
        text.truncate(len);
        self.active()?;
        Ok(FileOutput { text, truncated })
    }

    pub fn list_files(&self, path: &str) -> Result<FileOutput> {
        self.active()?;
        let path = path.strip_suffix(['/', '\\']).unwrap_or(path);
        let dir = open_dir(&self.0.root, &relative_parts(path)?)?;
        let mut budget = ScanBudget::default();
        let mut lines = Vec::new();
        for entry in dir.entries()? {
            if !budget.entry() {
                break;
            }
            self.active()?;
            let Some((name, metadata)) = visible_entry(&dir, entry)? else {
                continue;
            };
            if metadata.is_dir() {
                lines.push(format!("{name}/"));
            } else if metadata.nlink() == 1 {
                lines.push(name);
            }
            if lines.len() > MAX_RESULTS {
                break;
            }
        }
        lines.sort_unstable();
        let mut output = FileOutput {
            text: String::new(),
            truncated: budget.exhausted || lines.len() > MAX_RESULTS,
        };
        for line in lines.into_iter().take(MAX_RESULTS) {
            if !output.push_line(&line) {
                break;
            }
        }
        Ok(output)
    }

    pub fn search_files(&self, path: &str, query: &str) -> Result<FileOutput> {
        self.active()?;
        ensure!(
            !query.is_empty() && query.len() <= MAX_FILE_BYTES,
            "Enter a literal search query"
        );
        let parts = relative_parts(path)?;
        let mut search = FileSearch {
            grant: self,
            query,
            budget: ScanBudget::default(),
            output: FileOutput::default(),
            hits: 0,
        };
        if let Some((name, parents)) = parts.split_last() {
            let parent = open_dir(&self.0.root, parents)?;
            let metadata = parent.symlink_metadata(name)?;
            ensure!(
                !blocked_metadata(&metadata),
                "Links and hidden files are not accessible"
            );
            let mut display = parts.join("/");
            if metadata.is_dir() {
                search.walk(&open_dir(&parent, &[*name])?, &mut display, parts.len())?;
            } else {
                let (text, _) = read_text(&parent, name)?.context("File no longer exists")?;
                search.match_text(&display, &text);
            }
        } else {
            search.walk(&self.0.root, &mut String::new(), 0)?;
        }
        self.active()?;
        search.output.truncated |= search.budget.exhausted;
        Ok(search.output)
    }

    pub(crate) fn preview_change(
        &self,
        binding: WriteBinding,
        change: Change,
    ) -> Result<(PendingChange, WriteReview)> {
        self.active()?;
        ensure!(binding.page_id == self.0.page_id, "Wrong chat");
        let (path, kind, details) = match &change {
            Change::Folder(path) => (
                path,
                WriteKind::CreateFolder,
                format!("Create folder {path:?}"),
            ),
            Change::Move(path, to) => (
                path,
                WriteKind::Move,
                format!("Move {path:?} to {to:?} without replacing any file."),
            ),
            Change::Delete(path) => (
                path,
                WriteKind::Delete,
                format!("Permanently delete {path:?}. This cannot be undone."),
            ),
        };
        let (parent, name) = self.parent(path)?;
        let source = if matches!(change, Change::Folder(_)) {
            absent(&parent, name)?;
            None
        } else {
            Some(file_state(&parent, name)?)
        };
        let destination = if let Change::Move(_, to) = &change {
            let (dir, name) = self.parent(to)?;
            absent(&dir, name)?;
            Some(Identity::of(&dir.dir_metadata()?))
        } else {
            None
        };
        let review = WriteReview {
            path: self.path().display().to_string(),
            kind,
            diff: details,
        };
        Ok((
            PendingChange {
                grant: self.0.clone(),
                binding,
                change,
                parent: Identity::of(&parent.dir_metadata()?),
                source,
                destination,
            },
            review,
        ))
    }

    fn parent<'a>(&self, path: &'a str) -> Result<(Dir, &'a str)> {
        let parts = relative_parts(path)?;
        let (name, parents) = parts
            .split_last()
            .context("Choose a relative path below the folder")?;
        Ok((open_dir(&self.0.root, parents)?, *name))
    }

    pub(crate) fn approve_change(
        &self,
        binding: WriteBinding,
        pending: PendingChange,
    ) -> Result<()> {
        self.active()?;
        ensure!(
            binding == pending.binding && Arc::ptr_eq(&self.0, &pending.grant),
            "Approval is no longer valid"
        );
        let path = match &pending.change {
            Change::Folder(path) | Change::Delete(path) | Change::Move(path, _) => path,
        };
        let (dir, name) = self.parent(path)?;
        ensure!(
            Identity::of(&dir.dir_metadata()?) == pending.parent,
            "Folder changed"
        );
        if let Some(state) = pending.source {
            ensure!(
                file_state(&dir, name)? == state,
                "File changed since review"
            );
        }
        self.active()?;
        match &pending.change {
            Change::Folder(_) => dir.create_dir(name)?,
            Change::Delete(_) => dir.remove_file(name)?,
            Change::Move(_, to) => {
                let (dest, target) = self.parent(to)?;
                ensure!(
                    Some(Identity::of(&dest.dir_metadata()?)) == pending.destination,
                    "Destination changed"
                );
                // Unlike rename, hard_link fails atomically if the destination exists.
                dir.hard_link(name, &dest, target)
                    .context("Cannot move across filesystems or overwrite another file")?;
                dir.remove_file(name).context(
                    "Destination created but original could not be removed; both names remain",
                )?;
            }
        }
        Ok(())
    }

    pub fn preview_write(
        &self,
        binding: WriteBinding,
        path: &str,
        content: String,
    ) -> Result<(PendingWrite, WriteReview)> {
        self.active()?;
        ensure!(
            self.0.page_id == binding.page_id,
            "Folder access belongs to another chat"
        );
        validate_text(&content)?;
        let parts = relative_parts(path)?;
        let (name, parents) = parts.split_last().context("Choose a file path")?;
        let dir = open_dir(&self.0.root, parents)?;
        let parent = Identity::of(&dir.dir_metadata()?);
        let snapshot = read_text(&dir, name)?;
        let prior = snapshot
            .as_ref()
            .map(|(text, meta)| Fingerprint::of(text, meta))
            .transpose()?;
        let before = snapshot.map(|(text, _)| text);
        let path = parts.join("/");
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(250))
            .diff_lines(before.as_deref().unwrap_or_default(), &content)
            .unified_diff()
            .header(if before.is_some() { &path } else { "/dev/null" }, &path)
            .to_string();
        self.active()?;
        let review = WriteReview {
            path: path.clone(),
            kind: if prior.is_some() {
                WriteKind::Replace
            } else {
                WriteKind::Create
            },
            diff,
        };
        Ok((
            PendingWrite {
                grant: self.0.clone(),
                binding,
                path,
                parent,
                prior,
                content,
            },
            review,
        ))
    }

    /// The app passes its current chat/turn/call binding only after explicit approval.
    pub fn approve_write(&self, binding: WriteBinding, preview: PendingWrite) -> Result<()> {
        self.active()?;
        ensure!(
            Arc::ptr_eq(&self.0, &preview.grant) && binding == preview.binding,
            "This approval no longer belongs to the active folder and turn"
        );
        let parts = relative_parts(&preview.path)?;
        let (name, parents) = parts.split_last().context("Choose a file path")?;
        let dir =
            open_dir(&self.0.root, parents).context("Folder changed; review a fresh preview")?;
        ensure!(
            Identity::of(&dir.dir_metadata()?) == preview.parent,
            "Folder changed; review a fresh preview"
        );

        let mut staged = Staging::create(
            &dir,
            &preview.content,
            preview.prior.as_ref().map(|prior| &prior.permissions),
        )
        .context("Could not stage the file change")?;

        // Revalidate after staging, so no potentially expensive work separates validation and commit.
        let target_changed = "File changed; review a fresh preview";
        let fresh_parent = open_dir(&self.0.root, parents).context(target_changed)?;
        ensure!(
            Identity::of(&fresh_parent.dir_metadata()?) == preview.parent,
            "{target_changed}"
        );
        let current = read_text(&fresh_parent, name).context(target_changed)?;
        let current_fingerprint = current
            .as_ref()
            .map(|(text, meta)| Fingerprint::of(text, meta))
            .transpose()?;
        ensure!(current_fingerprint == preview.prior, "{target_changed}");
        ensure!(
            staged.still_named(),
            "Staged file changed; review a fresh preview"
        );
        self.active()?;
        if preview.prior.is_some() {
            // Portable atomic replacement. The OS does not offer a hash-conditional rename.
            dir.rename(&staged.name, &dir, name)
                .context("Could not replace the file")?;
            staged.committed = true;
        } else {
            dir.hard_link(&staged.name, &dir, name)
                .context("Could not create the file without overwriting an existing entry")?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Folder(String),
    Move(String, String),
    Delete(String),
}

pub(crate) struct PendingChange {
    grant: Arc<Grant>,
    binding: WriteBinding,
    change: Change,
    parent: Identity,
    source: Option<(Identity, u64, cap_std::time::SystemTime)>,
    destination: Option<Identity>,
}

fn file_state(dir: &Dir, name: &str) -> Result<(Identity, u64, cap_std::time::SystemTime)> {
    let (_, m) = open_regular(dir, name)?.context("File not found")?;
    Ok((Identity::of(&m), m.len(), m.modified()?))
}

fn absent(dir: &Dir, name: &str) -> Result<()> {
    ensure!(
        matches!(dir.symlink_metadata(name),Err(e) if e.kind()==io::ErrorKind::NotFound),
        "Destination already exists or is inaccessible"
    );
    Ok(())
}

struct Staging<'a> {
    dir: &'a Dir,
    name: String,
    identity: Identity,
    committed: bool,
}

impl<'a> Staging<'a> {
    fn create(dir: &'a Dir, content: &str, permissions: Option<&Permissions>) -> io::Result<Self> {
        let name = format!(".kohami-{}.tmp", Uuid::new_v4());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = dir.open_with(&name, &options)?;
        let metadata = match file.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                drop(file);
                let _ = dir.remove_file(&name);
                return Err(error);
            }
        };
        let staged = Self {
            dir,
            name,
            identity: Identity::of(&metadata),
            committed: false,
        };
        let written = (|| {
            file.write_all(content.as_bytes())?;
            if let Some(permissions) = permissions {
                file.set_permissions(replacement_permissions(permissions))?;
            }
            file.sync_all()
        })();
        drop(file);
        written?;
        Ok(staged)
    }

    fn still_named(&self) -> bool {
        self.dir.symlink_metadata(&self.name).is_ok_and(|metadata| {
            metadata.is_file()
                && !blocked_metadata(&metadata)
                && Identity::of(&metadata) == self.identity
        })
    }
}

impl Drop for Staging<'_> {
    fn drop(&mut self) {
        if !self.committed && self.still_named() {
            let _ = self.dir.remove_file(&self.name);
        }
    }
}

#[derive(PartialEq, Eq)]
struct Identity(u64, u64);
impl Identity {
    fn of(metadata: &Metadata) -> Self {
        Self(metadata.dev(), metadata.ino())
    }
}

#[derive(PartialEq, Eq)]
struct Fingerprint {
    identity: Identity,
    hash: [u8; 32],
    modified: cap_std::time::SystemTime,
    permissions: Permissions,
}

impl Fingerprint {
    fn of(text: &str, metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            identity: Identity::of(metadata),
            hash: Sha256::digest(text.as_bytes()).into(),
            modified: metadata.modified()?,
            permissions: metadata.permissions(),
        })
    }
}

fn replacement_permissions(permissions: &Permissions) -> Permissions {
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt;
        Permissions::from_mode(permissions.mode() & 0o777)
    }
    #[cfg(windows)]
    {
        permissions.clone()
    }
}

fn relative_parts(path: &str) -> Result<Vec<&str>> {
    let path = path
        .strip_prefix("./")
        .or_else(|| path.strip_prefix(".\\"))
        .unwrap_or(path);
    if path == "." {
        return Ok(Vec::new());
    }
    ensure!(
        !path.is_empty() && path.len() <= 4096,
        "Enter a relative file or folder path"
    );
    let parts: Vec<_> = path.split(['/', '\\']).collect();
    ensure!(
        parts.len() <= MAX_DEPTH && parts.iter().all(|name| allowed_name(name)),
        "Use a relative path without traversal, hidden entries or private keys"
    );
    Ok(parts)
}

pub(crate) fn allowed_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return false;
    }
    #[cfg(windows)]
    if name.contains('~') {
        return false;
    } // Do not grant DOS short-name aliases to protected names.

    let lower = name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or_default().trim_end();
    if matches!(
        stem,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "conin$"
            | "conout$"
            | "private_key"
            | "private-key"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "id_ecdsa_sk"
            | "id_ed25519_sk"
    ) || ["com", "lpt"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }) {
        return false;
    }
    ![".key", ".pem", ".p12", ".pfx", ".ppk", ".jks", ".keystore"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

pub(crate) fn blocked_metadata(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt as _;
        const HIDDEN_OR_REPARSE: u32 = 0x0002 | 0x0400;
        if metadata.file_attributes() & HIDDEN_OR_REPARSE != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

pub(crate) fn open_dir(root: &Dir, parts: &[&str]) -> Result<Dir> {
    let mut directory = root.try_clone()?;
    for part in parts {
        let next = directory.open_dir_nofollow(part)?;
        ensure!(
            !blocked_metadata(&next.dir_metadata()?),
            "Links and hidden folders are not accessible"
        );
        directory = next;
    }
    Ok(directory)
}

pub(crate) fn open_regular(dir: &Dir, name: &str) -> io::Result<Option<(File, Metadata)>> {
    let before = match dir.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !before.is_file() || blocked_metadata(&before) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Only regular files without links are accessible",
        ));
    }
    let mut flags = OpenOptions::new();
    flags.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        flags.custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &flags)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || blocked_metadata(&metadata) || metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Only regular files without links are accessible",
        ));
    }
    Ok(Some((file, metadata)))
}

fn validate_text(text: &str) -> Result<()> {
    ensure!(text.len() <= MAX_FILE_BYTES, "File is larger than 1 MiB");
    ensure!(
        !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t')),
        "Only UTF-8 text files are accessible"
    );
    ensure!(
        !text.lines().any(|line| {
            let line = line.trim_start_matches([' ', '\t', '\u{feff}']);
            (line.starts_with("-----BEGIN ") && line.contains("PRIVATE KEY-----"))
                || line.starts_with("PuTTY-User-Key-File-")
                || line.starts_with("AGE-SECRET-KEY-1")
        }),
        "Private keys are not accessible"
    );
    Ok(())
}

fn read_text(dir: &Dir, name: &str) -> Result<Option<(String, Metadata)>> {
    let mut text = String::new();
    Ok(read_text_into(dir, name, &mut text)?.map(|metadata| (text, metadata)))
}

fn read_text_into(dir: &Dir, name: &str, text: &mut String) -> Result<Option<Metadata>> {
    let Some((file, metadata)) = open_regular(dir, name)? else {
        return Ok(None);
    };
    ensure!(
        metadata.len() <= MAX_FILE_BYTES as u64,
        "File is larger than 1 MiB"
    );
    text.clear();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_string(text)
        .context("Could not read UTF-8 text")?;
    validate_text(text)?;
    Ok(Some(metadata))
}

fn visible_entry(
    dir: &Dir,
    entry: io::Result<cap_std::fs::DirEntry>,
) -> Result<Option<(String, Metadata)>> {
    let entry = entry?;
    let Ok(name) = entry.file_name().into_string() else {
        return Ok(None);
    };
    if !allowed_name(&name) {
        return Ok(None);
    }
    let metadata = match dir.symlink_metadata(&name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(
        (!blocked_metadata(&metadata) && (metadata.is_dir() || metadata.is_file()))
            .then_some((name, metadata)),
    )
}

#[derive(Default)]
struct ScanBudget {
    entries: usize,
    bytes: usize,
    exhausted: bool,
}
impl ScanBudget {
    fn entry(&mut self) -> bool {
        self.entries += 1;
        self.exhausted |= self.entries > MAX_SCAN_ENTRIES;
        !self.exhausted
    }
    fn file(&mut self, metadata: &Metadata) -> bool {
        self.bytes += metadata.len().min(MAX_FILE_BYTES as u64) as usize;
        self.exhausted |= self.bytes > MAX_SCAN_BYTES;
        !self.exhausted
    }
}

struct FileSearch<'a> {
    grant: &'a FileGrant,
    query: &'a str,
    output: FileOutput,
    budget: ScanBudget,
    hits: usize,
}

impl FileSearch<'_> {
    fn walk(&mut self, dir: &Dir, path: &mut String, depth: usize) -> Result<bool> {
        if depth == MAX_DEPTH {
            self.output.truncated = true;
            return Ok(true);
        }
        let mut scratch = String::new();
        for entry in dir.entries()? {
            self.grant.active()?;
            if !self.budget.entry() {
                return Ok(false);
            }
            let Some((name, metadata)) = visible_entry(dir, entry)? else {
                continue;
            };
            let parent_len = path.len();
            if parent_len != 0 {
                path.push('/');
            }
            path.push_str(&name);
            if metadata.is_dir() {
                // Entries can disappear or become inaccessible during recursive search.
                if let Ok(child) = open_dir(dir, &[&name])
                    && !self.walk(&child, path, depth + 1)?
                {
                    return Ok(false);
                }
            } else if metadata.len() <= MAX_FILE_BYTES as u64 {
                if !self.budget.file(&metadata) {
                    return Ok(false);
                }
                if matches!(read_text_into(dir, &name, &mut scratch), Ok(Some(_)))
                    && !self.match_text(path, &scratch)
                {
                    return Ok(false);
                }
            }
            path.truncate(parent_len);
        }
        Ok(true)
    }

    fn match_text(&mut self, path: &str, text: &str) -> bool {
        let mut scanned = 0;
        let mut line_number = 1;
        let mut line_start = 0;
        let mut last_hit = None;
        for (offset, found) in text.match_indices(self.query) {
            let delta = &text[scanned..offset];
            if let Some(newline) = delta.rfind('\n') {
                line_start = scanned + newline + 1;
                line_number += delta.bytes().filter(|&byte| byte == b'\n').count();
            }
            scanned = offset;
            if last_hit == Some(line_number) {
                continue;
            }
            if self.hits == MAX_RESULTS {
                self.output.truncated = true;
                return false;
            }
            let start = text.ceil_char_boundary(offset.saturating_sub(100).max(line_start));
            let end_of_match = offset + found.len();
            let end = end_of_match
                + text[end_of_match..]
                    .find('\n')
                    .unwrap_or(text.len() - end_of_match);
            let fragment = &text[start..end];
            let snippet = clip_utf8(fragment, 512);
            let mut row = format!("{path}:{line_number}: ");
            if start > line_start {
                row.push('…');
            }
            for ch in snippet.chars() {
                match ch {
                    '\r' => row.push_str("\\r"),
                    '\n' => row.push_str("\\n"),
                    ch => row.push(ch),
                }
            }
            if snippet.len() < fragment.len() {
                row.push('…');
            }
            if !self.output.push_line(&row) {
                return false;
            }
            self.output.truncated |= start > line_start || snippet.len() < fragment.len();
            self.hits += 1;
            last_hit = Some(line_number);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const BINDING: WriteBinding = WriteBinding {
        page_id: 3,
        turn_id: 9,
        call_id: 1,
    };

    #[test]
    fn organizing_large_downloads_never_overwrites_or_deletes_changed_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let grant = FileGrant::open(3, root)?;
        fs::File::create(root.join("big.zip"))?.set_len(2_000_000)?;
        assert_eq!(grant.list_files(".")?.text, "big.zip\n");
        let preview = |change| grant.preview_change(BINDING, change).map(|v| v.0);
        let folder = preview(Change::Folder("Archives".into()))?;
        assert!(!root.join("Archives").exists());
        grant.approve_change(BINDING, folder)?;
        let dest = "Archives/big.zip";
        let mv = || preview(Change::Move("big.zip".into(), dest.into()));
        let first = mv()?;
        fs::write(root.join(dest), "keep")?;
        assert!(grant.approve_change(BINDING, first).is_err());
        assert_eq!(fs::read(root.join(dest))?, b"keep");
        fs::remove_file(root.join(dest))?;
        grant.approve_change(BINDING, mv()?)?;
        assert!(!root.join("big.zip").exists());
        let delete = || preview(Change::Delete(dest.into()));
        let old = delete()?;
        fs::write(root.join(dest), "changed")?;
        assert!(grant.approve_change(BINDING, old).is_err());
        assert!(preview(Change::Folder("../escape".into())).is_err());
        assert!(preview(Change::Delete("Archives".into())).is_err());
        grant.approve_change(BINDING, delete()?)?;
        assert!(!root.join(dest).exists());
        Ok(())
    }

    #[test]
    fn approval_is_exact_and_bound_to_folder_and_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("note.txt");
        fs::write(&file, "blue\n")?;
        let grant = FileGrant::open(3, dir.path())?;
        let (preview, review) = grant.preview_write(BINDING, "note.txt", "green\n".into())?;
        assert!(review.diff.contains("-blue\n+green\n"));
        drop(preview);
        assert_eq!(fs::read_to_string(&file)?, "blue\n");

        let (preview, _) = grant.preview_write(BINDING, "note.txt", "green\n".into())?;
        let other_grant = FileGrant::open(3, dir.path())?;
        assert!(other_grant.approve_write(BINDING, preview).is_err());
        let (preview, _) = grant.preview_write(BINDING, "note.txt", "green\n".into())?;
        assert!(
            grant
                .approve_write(
                    WriteBinding {
                        turn_id: 10,
                        ..BINDING
                    },
                    preview
                )
                .is_err()
        );
        let (preview, _) = grant.preview_write(BINDING, "note.txt", "green\n".into())?;
        fs::write(&file, "red\n")?;
        assert!(grant.approve_write(BINDING, preview).is_err());
        assert_eq!(fs::read_to_string(&file)?, "red\n");

        let (preview, _) = grant.preview_write(BINDING, "note.txt", "green\n".into())?;
        grant.approve_write(BINDING, preview)?;
        assert_eq!(fs::read_to_string(&file)?, "green\n");
        let (preview, _) = grant.preview_write(BINDING, "note.txt", "red\n".into())?;
        grant.revoke();
        assert!(grant.approve_write(BINDING, preview).is_err());
        assert_eq!(fs::read_to_string(&file)?, "green\n");
        Ok(())
    }

    #[test]
    fn creation_never_clobbers_and_checks_replaced_parent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("sub"))?;
        let grant = FileGrant::open(3, dir.path())?;
        let (preview, _) = grant.preview_write(BINDING, "sub/new.txt", "new".into())?;
        fs::write(dir.path().join("sub/new.txt"), "concurrent")?;
        assert!(grant.approve_write(BINDING, preview).is_err());
        assert_eq!(
            fs::read_to_string(dir.path().join("sub/new.txt"))?,
            "concurrent"
        );
        assert_eq!(fs::read_dir(dir.path().join("sub"))?.count(), 1);
        let (preview, _) = grant.preview_write(BINDING, "sub/second.txt", "new".into())?;
        fs::rename(dir.path().join("sub"), dir.path().join("moved"))?;
        fs::create_dir(dir.path().join("sub"))?;
        assert!(grant.approve_write(BINDING, preview).is_err());
        assert!(!dir.path().join("sub/second.txt").exists());
        assert!(!dir.path().join("moved/second.txt").exists());
        let (preview, _) = grant.preview_write(BINDING, "sub/second.txt", "new\r\n".into())?;
        grant.approve_write(BINDING, preview)?;
        assert_eq!(fs::read(dir.path().join("sub/second.txt"))?, b"new\r\n");
        Ok(())
    }

    #[test]
    fn limits_and_literal_matching_do_not_expose_secrets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("note.txt"), "a.*b\nsecond\n")?;
        fs::write(dir.path().join(".env.local"), "a.*b secret")?;
        fs::write(dir.path().join("binary.txt"), b"a.*b\0")?;
        fs::write(dir.path().join("different.txt"), "axx b\n")?;
        fs::write(
            dir.path().join("unclear.txt"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\na.*b",
        )?;
        fs::write(dir.path().join("large.txt"), "😀".repeat(MAX_OUTPUT_BYTES))?;
        let grant = FileGrant::open(3, dir.path())?;
        for path in [
            "../note.txt",
            "/note.txt",
            "C:\\note.txt",
            "note.txt:secret",
            ".env.local",
            "binary.txt",
            "unclear.txt",
        ] {
            assert!(grant.read_file(path).is_err(), "accepted {path}");
        }
        assert_eq!(grant.search_files(".", "a.*b")?.text, "note.txt:1: a.*b\n");
        assert!(
            grant
                .search_files("note.txt", "b\nsecond")?
                .text
                .contains("a.*b\\nsecond")
        );
        let listing = grant.list_files(".")?.text;
        assert!(listing.contains("binary.txt"));
        assert!(!listing.contains(".env.local"));
        let output = grant.read_file("large.txt")?;
        assert!(output.truncated);
        assert_eq!(output.text.len(), MAX_OUTPUT_BYTES);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_hard_links_do_not_grant_access() -> Result<()> {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let private = outside.path().join("private.txt");
        fs::write(&private, "private")?;
        symlink(outside.path(), dir.path().join("escape"))?;
        fs::hard_link(&private, dir.path().join("link.txt"))?;
        let grant = FileGrant::open(3, dir.path())?;
        assert!(grant.read_file("escape/private.txt").is_err());
        assert!(grant.read_file("link.txt").is_err());
        let path = dir.path().join("note.txt");
        fs::write(&path, "original")?;
        let (preview, _) = grant.preview_write(BINDING, "note.txt", "changed".into())?;
        fs::remove_file(&path)?;
        symlink(&private, &path)?;
        assert!(grant.approve_write(BINDING, preview).is_err());
        assert_eq!(fs::read_to_string(&private)?, "private");
        Ok(())
    }
}
