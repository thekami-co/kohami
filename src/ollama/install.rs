use super::Ollama;
use crate::{store, updates};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::{NamedTempFile, TempDir};
use tokio::{
    process::{Child, Command},
    sync::watch,
    time,
};
use tokio_util::sync::CancellationToken;

const VERSION: &str = "v0.40.25";
const RECEIPT: &str = ".kohami-sha256";
const CANCELLED: &str = "Ollama setup cancelled.";

pub(crate) struct Bundle {
    pub(crate) asset: &'static str,
    pub(crate) bytes: u64,
    pub(crate) sha256: &'static str,
    pub(crate) executable: &'static str,
}

pub(crate) fn bundle() -> Option<&'static Bundle> {
    use std::env::consts::{ARCH, OS};

    match (OS, ARCH) {
        ("linux", "x86_64") => Some(&Bundle {
            asset: "ollama-linux-amd64.tar.zst",
            bytes: 1_756_992_961,
            sha256: "48dae470e2cf4a5d42d36dcf8a9364facef4bd277bf2a7a5e7518a9991d4ef99",
            executable: "bin/ollama",
        }),
        ("linux", "aarch64") => Some(&Bundle {
            asset: "ollama-linux-arm64.tar.zst",
            bytes: 1_822_796_688,
            sha256: "e85f9bcde66b574ae60548380d0edccc985e4d90d833c9a0f7e1891a916730d5",
            executable: "bin/ollama",
        }),
        ("windows", "x86_64") => Some(&Bundle {
            asset: "ollama-windows-amd64.zip",
            bytes: 1_808_745_969,
            sha256: "200af8fb0c11526e1f35fff6302edd18908e571da77d30a228eeed49a73b0ec1",
            executable: "ollama.exe",
        }),
        ("windows", "aarch64") => Some(&Bundle {
            asset: "ollama-windows-arm64.zip",
            bytes: 466_513_638,
            sha256: "52b7b14809a96b14f982600a73dac4d23b9d53bdda49ead6018ea0fdb8570d3a",
            executable: "ollama.exe",
        }),
        ("macos", "x86_64" | "aarch64") => Some(&Bundle {
            asset: "ollama-darwin.tgz",
            bytes: 195_338_844,
            sha256: "156f23311c9c6fe4c103f9f8dcbb9333856993d670991ab77205cfe23eadd988",
            executable: "ollama",
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallStage {
    Downloading(u64, u64),
    Verifying,
    Extracting,
    Starting,
}

fn directory_exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(metadata) => {
            ensure!(metadata.is_dir(), "Unexpected Ollama installation path.");
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn check_executable(root: &Path, bundle: &Bundle) -> Result<()> {
    let path = root.join(bundle.executable);
    ensure!(
        directory_exists(path.parent().context("Missing Ollama directory.")?)?,
        "Missing Ollama directory."
    );
    let metadata = path
        .symlink_metadata()
        .context("Missing Ollama executable.")?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "Invalid Ollama executable."
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o100 != 0,
            "Ollama is not executable."
        );
    }
    Ok(())
}

fn managed_at(base: &Path, bundle: &Bundle) -> Result<Option<PathBuf>> {
    ensure!(base.is_absolute(), "Invalid local data directory.");
    let root = base.join(VERSION);
    if !directory_exists(base)? || !directory_exists(&root)? {
        return Ok(None);
    }
    // A pre-existing directory with the same name is not necessarily ours.
    let receipt = root.join(RECEIPT);
    let metadata = receipt.symlink_metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.len() == 64
            && fs::read(receipt)? == bundle.sha256.as_bytes(),
        "Unexpected Ollama installation."
    );
    check_executable(&root, bundle)?;
    Ok(Some(root.join(bundle.executable)))
}

pub(crate) fn managed() -> Result<Option<PathBuf>> {
    let Some(bundle) = bundle() else {
        return Ok(None);
    };
    managed_at(&store::data_dir()?.join("ollama"), bundle)
}

pub(crate) async fn install(
    cancel: CancellationToken,
    progress: watch::Sender<InstallStage>,
) -> Result<PathBuf> {
    ensure!(!cancel.is_cancelled(), CANCELLED);
    let bundle = bundle().context("No Ollama package for this computer.")?;
    let base = store::data_dir()?.join("ollama");
    let executable = if let Some(existing) = managed_at(&base, bundle)? {
        existing
    } else {
        fs::create_dir_all(&base)?;
        let staging = tempfile::tempdir_in(&base)?;
        progress.send_replace(InstallStage::Downloading(0, bundle.bytes));
        let file = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!(CANCELLED),
            result = download(staging.path(), bundle, &progress) => result?,
        };
        progress.send_replace(InstallStage::Extracting);
        tokio::task::spawn_blocking(move || publish(staging, file, &base, bundle, &cancel))
            .await
            .context("Ollama extraction stopped.")??
    };
    progress.send_replace(InstallStage::Starting);
    Ok(executable)
}

async fn download(
    directory: &Path,
    bundle: &Bundle,
    progress: &watch::Sender<InstallStage>,
) -> Result<NamedTempFile> {
    let response = updates::client(updates::github_redirects())?
        .get(format!(
            "https://github.com/ollama/ollama/releases/download/{VERSION}/{}",
            bundle.asset
        ))
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK
            && response.content_length().is_none_or(|n| n == bundle.bytes),
        "GitHub did not send the expected Ollama package."
    );
    let (bytes, mut reports) = watch::channel((0, bundle.bytes));
    let mut save = std::pin::pin!(updates::save_verified(
        directory,
        response.bytes_stream(),
        bundle.bytes,
        bundle.sha256,
        &bytes,
    ));
    loop {
        tokio::select! {
            _ = reports.changed() => {
                let (received, total) = *reports.borrow_and_update();
                if received == total {
                    progress.send_replace(InstallStage::Verifying);
                    return save.await;
                }
                progress.send_replace(InstallStage::Downloading(received, total));
            }
            result = &mut save => {
                let file = result?;
                progress.send_replace(InstallStage::Verifying);
                return Ok(file);
            }
        }
    }
}

fn publish(
    staging: TempDir,
    mut file: NamedTempFile,
    base: &Path,
    bundle: &Bundle,
    cancel: &CancellationToken,
) -> Result<PathBuf> {
    let tree = staging.path().join("tree");
    fs::create_dir(&tree)?;
    file.rewind()?;
    unpack(file.as_file(), &tree, cancel).context("Could not unpack Ollama.")?;
    check_executable(&tree, bundle)?;
    File::create_new(tree.join(RECEIPT))?.write_all(bundle.sha256.as_bytes())?;
    let target = base.join(VERSION);
    ensure!(!cancel.is_cancelled(), CANCELLED);
    renamore::rename_exclusive(tree, &target)
        .context("Could not publish the Ollama installation.")?;
    Ok(target.join(bundle.executable))
}

fn check_path(path: &Path) -> Result<()> {
    ensure!(
        path.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "Invalid path in Ollama package."
    );
    Ok(())
}

// A single library in a bundle may be several gigabytes. Don't wait for the
// next archive entry before responding to cancellation.
struct Cancellable<'a, R>(R, &'a CancellationToken);

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.is_cancelled() {
            return Err(io::Error::other(CANCELLED));
        }
        self.0.read(buf)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unpack(file: &File, root: &Path, cancel: &CancellationToken) -> Result<()> {
    #[cfg(target_os = "linux")]
    let reader = zstd::Decoder::new(file)?;
    #[cfg(target_os = "macos")]
    let reader = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(Cancellable(reader, cancel));
    archive.set_overwrite(false);
    let mut symlinks = Vec::new();
    let mut hardlinks = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        check_path(&path)?;
        let kind = entry.header().entry_type();
        if kind.is_file() || kind.is_dir() {
            ensure!(entry.unpack_in(root)?, "Invalid Ollama package path.");
            continue;
        }
        ensure!(
            kind.is_symlink() || kind.is_hard_link(),
            "Unexpected archive entry."
        );
        let target = entry
            .link_name()?
            .context("Missing link target.")?
            .into_owned();
        let dest = root.join(&path);
        // Create every parent before any links so no write can follow a link.
        fs::create_dir_all(dest.parent().context("Invalid link destination.")?)?;
        if kind.is_symlink() {
            ensure!(target.is_relative(), "Absolute symlink in Ollama package.");
            symlinks.push((dest, target));
        } else {
            check_path(&target)?;
            hardlinks.push((dest, root.join(target)));
        }
    }
    for (dest, target) in hardlinks {
        ensure!(target.symlink_metadata()?.is_file(), "Invalid hard link.");
        fs::hard_link(target, dest)?;
    }
    for (dest, target) in &symlinks {
        std::os::unix::fs::symlink(target, dest)?;
    }
    // Library aliases may chain or use ../ to reach a sibling directory.
    let root = root.canonicalize()?;
    for (mut dest, target) in symlinks {
        dest.pop();
        for component in target.components() {
            dest.push(component);
            // A link that leaves staging then re-enters it would break on rename.
            if component == Component::ParentDir {
                ensure!(
                    dest.canonicalize()?.starts_with(&root),
                    "Link escapes Ollama package."
                );
            }
        }
        ensure!(
            dest.canonicalize()?.starts_with(&root),
            "Link escapes Ollama package."
        );
    }
    Ok(())
}

#[cfg(windows)]
fn unpack(file: &File, root: &Path, cancel: &CancellationToken) -> Result<()> {
    let mut zip = zip::ZipArchive::new(file)?;
    for i in 0..zip.len() {
        ensure!(!cancel.is_cancelled(), CANCELLED);
        let entry = zip.by_index(i)?;
        check_path(Path::new(entry.name()))?;
        let path = entry
            .enclosed_name()
            .context("Invalid Ollama package path.")?;
        ensure!(
            !entry.name().contains(':')
                && !entry.is_symlink()
                && matches!(
                    entry.unix_mode().unwrap_or_default() & 0o170000,
                    0 | 0o100000 | 0o040000
                ),
            "Unexpected archive entry."
        );
        let dest = root.join(path);
        if entry.is_dir() {
            fs::create_dir_all(dest)?;
        } else {
            fs::create_dir_all(dest.parent().context("Invalid file destination.")?)?;
            let mut output = File::create_new(dest)?;
            let size = entry.size();
            let written = io::copy(&mut Cancellable(entry, cancel), &mut output)?;
            ensure!(written == size, "Incomplete file in Ollama package.");
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn unpack(_: &File, _: &Path, _: &CancellationToken) -> Result<()> {
    bail!("No Ollama package for this computer.")
}

pub(crate) async fn start(
    ollama: &Ollama,
    executable: PathBuf,
    cancel: &CancellationToken,
) -> Result<Option<Child>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!(CANCELLED),
        result = ollama.running() => if result? { return Ok(None); },
    }
    ensure!(
        managed()?.as_ref() == Some(&executable),
        "Not a managed Ollama executable."
    );
    ensure!(!cancel.is_cancelled(), CANCELLED);
    let mut command = Command::new(executable);
    command
        .arg("serve")
        .env("OLLAMA_HOST", "127.0.0.1:11434")
        .env("OLLAMA_NO_CLOUD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command.spawn().context("Could not start Ollama.")?;
    let owned = wait_until_ready(
        || ollama.running(),
        async { child.wait().await.map(|_| ()) },
        cancel,
        Duration::from_secs(30),
    )
    .await?;
    Ok(owned.then_some(child))
}

async fn wait_until_ready<F: Future<Output = Result<bool>>>(
    mut running: impl FnMut() -> F,
    exited: impl Future<Output = io::Result<()>>,
    cancel: &CancellationToken,
    limit: Duration,
) -> Result<bool> {
    let mut poll = time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let ready = async {
        tokio::select! {
            biased;
            status = exited => {
                status?;
                // Another server may have won the race to bind the port.
                ensure!(running().await?, "Ollama exited before it was ready.");
                Ok(false)
            }
            () = async {
                loop {
                    poll.tick().await;
                    if matches!(running().await, Ok(true)) {
                        break;
                    }
                }
            } => Ok(true),
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!(CANCELLED),
        _ = time::sleep(limit) => bail!("Ollama took too long to start."),
        result = ready => result,
    }
}

#[cfg(all(
    test,
    any(target_os = "linux", target_os = "macos", windows),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    #[derive(Clone, Copy)]
    enum Entry<'a> {
        Binary(&'a str),
        Alias(&'a str, &'a str),
        #[cfg(unix)]
        HardLink(&'a str, &'a str),
        #[cfg(unix)]
        Device,
    }
    use Entry::*;

    #[cfg(unix)]
    fn fixture(file: &mut NamedTempFile, entries: &[Entry<'_>]) -> Result<()> {
        use tar::EntryType;

        #[cfg(target_os = "linux")]
        let encoder = zstd::Encoder::new(file, 1)?;
        #[cfg(target_os = "macos")]
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for &entry in entries {
            let (path, kind, target) = match entry {
                Binary(path) => (path, EntryType::Regular, None),
                Alias(path, target) => (path, EntryType::Symlink, Some(target)),
                HardLink(path, target) => (path, EntryType::Link, Some(target)),
                Device => ("device", EntryType::Char, None),
            };
            let mut header = tar::Header::new_gnu();
            // set_path deliberately rejects the traversal fixtures.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            if let Some(target) = target {
                header.set_link_name(target)?;
            }
            let data: &[u8] = if kind.is_file() { b"cli" } else { b"" };
            header.set_entry_type(kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_mtime(1);
            header.set_cksum();
            archive.append(&header, data)?;
        }
        archive.into_inner()?.finish()?;
        Ok(())
    }

    #[cfg(windows)]
    fn fixture(file: &mut NamedTempFile, entries: &[Entry<'_>]) -> Result<()> {
        let mut archive = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for &entry in entries {
            match entry {
                Binary(path) => {
                    archive.start_file(path, options)?;
                    archive.write_all(b"cli")?;
                }
                Alias(path, target) => archive.add_symlink(path, target, options)?,
            }
        }
        archive.finish()?;
        Ok(())
    }

    fn stage(base: &Path, entries: &[Entry<'_>], cancel: &CancellationToken) -> Result<PathBuf> {
        let staging = tempfile::tempdir_in(base)?;
        let mut file = NamedTempFile::new_in(staging.path())?;
        fixture(&mut file, entries)?;
        publish(staging, file, base, bundle().unwrap(), cancel)
    }

    #[test]
    fn publishes_only_complete_executables_and_reuses_the_installed_copy() -> Result<()> {
        let base = tempfile::tempdir()?;
        let base = base.path();
        let bundle = bundle().unwrap();
        let cancel = CancellationToken::new();
        assert!(managed_at(base, bundle)?.is_none());
        assert!(stage(base, &[Binary("other")], &cancel).is_err());
        assert!(base.read_dir()?.next().is_none());

        let entries = [Binary(bundle.executable)];
        let path = stage(base, &entries, &cancel)?;
        assert_eq!(managed_at(base, bundle)?.as_ref(), Some(&path));
        assert_eq!(fs::read(&path)?, b"cli");
        assert!(stage(base, &entries, &cancel).is_err());
        assert_eq!(fs::read(&path)?, b"cli");
        fs::remove_file(path)?;
        assert!(managed_at(base, bundle).is_err());
        Ok(())
    }

    #[test]
    fn cancelled_or_conflicting_publication_leaves_no_staging_tree() -> Result<()> {
        let base = tempfile::tempdir()?;
        let base = base.path();
        let bundle = bundle().unwrap();
        let entries = [Binary(bundle.executable)];
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(stage(base, &entries, &cancel).is_err());
        assert!(base.read_dir()?.next().is_none());

        let conflict = base.join(VERSION);
        fs::create_dir(&conflict)?;
        assert!(managed_at(base, bundle).is_err());
        assert!(stage(base, &entries, &CancellationToken::new()).is_err());
        assert!(conflict.read_dir()?.next().is_none());
        assert_eq!(base.read_dir()?.count(), 1);
        Ok(())
    }

    #[test]
    fn rejects_archive_traversal_and_writes_through_links() -> Result<()> {
        let base = tempfile::tempdir()?;
        let cli = Binary(bundle().unwrap().executable);
        let cancel = CancellationToken::new();
        for invalid in [
            Binary("../../escaped"),
            Binary("lib/../escape"),
            Alias("outside", "../"),
            Alias("outside", "/"),
            Alias("outside", "../tree"),
        ] {
            assert!(stage(base.path(), &[cli, invalid], &cancel).is_err());
            assert!(base.path().read_dir()?.next().is_none());
        }
        let through_link = [cli, Alias("lib", "."), Binary("lib/escaped")];
        assert!(stage(base.path(), &through_link, &cancel).is_err());
        assert!(base.path().read_dir()?.next().is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn allows_in_tree_library_aliases_but_not_devices_or_redirected_executables() -> Result<()> {
        use std::os::unix::fs::symlink;

        let base = tempfile::tempdir()?;
        let bundle = bundle().unwrap();
        let cli = Binary(bundle.executable);
        let cancel = CancellationToken::new();
        assert!(stage(base.path(), &[cli, Device], &cancel).is_err());
        let library = Path::new(bundle.executable).with_file_name("library");
        let alias = [
            Binary(library.to_str().unwrap()),
            Alias(bundle.executable, "library"),
        ];
        assert!(stage(base.path(), &alias, &cancel).is_err());
        let entries = [
            cli,
            Alias("lib/lib.so", "../lib/lib.so.1"),
            HardLink("lib/lib.so.1", "lib/lib.so.2"),
            Binary("lib/lib.so.2"),
        ];
        let path = stage(base.path(), &entries, &cancel)?;
        let library = base.path().join(VERSION).join("lib/lib.so");
        assert_eq!(fs::read(&library)?, b"cli");
        fs::remove_file(&path)?;
        symlink(library, path)?;
        assert!(managed_at(base.path(), bundle).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn waits_for_health_and_distinguishes_a_racing_external_server() -> Result<()> {
        let cancel = CancellationToken::new();
        let limit = Duration::from_secs(30);
        let mut attempts = 0;
        let owned = wait_until_ready(
            || {
                attempts += 1;
                ready(Ok(attempts == 2))
            },
            pending(),
            &cancel,
            limit,
        )
        .await?;
        assert!(owned);
        assert_eq!(attempts, 2);
        assert!(!wait_until_ready(async || Ok(true), ready(Ok(())), &cancel, limit).await?);
        assert!(
            wait_until_ready(async || Ok(false), ready(Ok(())), &cancel, limit)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn timeout_and_cancellation_never_report_readiness() {
        let cancel = CancellationToken::new();
        assert!(
            wait_until_ready(async || Ok(false), pending(), &cancel, Duration::ZERO)
                .await
                .is_err()
        );
        cancel.cancel();
        assert!(
            wait_until_ready(
                async || Ok(true),
                pending(),
                &cancel,
                Duration::from_secs(30)
            )
            .await
            .is_err()
        );
    }
}
