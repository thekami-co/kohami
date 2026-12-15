use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use super::check_cancel;

pub(super) fn safe_relative(path: &Path) -> bool {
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

pub(super) fn extract(
    parts: Vec<PathBuf>,
    dest: &Path,
    expected_size: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut archive = zip::ZipArchive::new(io::BufReader::new(ArchiveParts::open(parts)?))?;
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
        extract(parts, &dest, report.len() as u64, &CancellationToken::new())?;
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
