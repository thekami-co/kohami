use anyhow::{Context, Result, bail, ensure};
use futures::{Stream, StreamExt};
use reqwest::{Client, StatusCode, Url, redirect::Policy};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use tokio::{io::AsyncWriteExt, sync::watch};
use tokio_util::sync::CancellationToken;

const TAG: Option<&str> = option_env!("KOHAMI_RELEASE_TAG");
const REPO: Option<&str> = option_env!("KOHAMI_RELEASE_REPO");

pub const VERSION: &str = match TAG {
    Some(tag) => tag,
    None => env!("CARGO_PKG_VERSION"),
};
pub const SUPPORTED: bool = cfg!(all(
    target_arch = "x86_64",
    any(target_os = "linux", windows)
)) && TAG.is_some()
    && REPO.is_some();

const ASSET: &str = if cfg!(windows) {
    "Kohami-Setup.exe"
} else {
    "Kohami.AppImage"
};
const MAX_METADATA: usize = 16 * 1024;
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;

#[derive(Clone)]
pub struct Release {
    pub tag: String,
    pub bytes: u64,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

fn version(tag: &str) -> Result<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).context("Invalid Kohami release version.")
}

impl Latest {
    fn offer(self, repo: &str, current: &Version) -> Result<Option<Release>> {
        if self.prerelease {
            return Ok(None);
        }
        let tag = self.tag_name;
        let candidate = version(&tag)?;
        if !candidate.pre.is_empty() || !candidate.cmp_precedence(current).is_gt() {
            return Ok(None);
        }

        let mut matches = self.assets.into_iter().filter(|asset| asset.name == ASSET);
        let asset = matches.next().context("No update for this platform.")?;
        ensure!(
            matches.next().is_none()
                && asset.state == "uploaded"
                && (1..=MAX_DOWNLOAD).contains(&asset.size)
                && asset.browser_download_url
                    == format!("https://github.com/{repo}/releases/download/{tag}/{ASSET}"),
            "Kohami could not verify the update details."
        );
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
            .context("GitHub did not provide a valid SHA-256 for this update.")?;
        Ok(Some(Release {
            tag,
            bytes: asset.size,
            url: asset.browser_download_url,
            sha256: sha256.to_ascii_lowercase(),
        }))
    }
}

fn github_asset_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

pub(crate) fn github_redirects() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() <= 5 && github_asset_host(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("Unexpected GitHub download redirect.")
        }
    })
}

pub(crate) fn client(redirects: Policy) -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("Kohami/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

fn latest_tag<'a>(repo: &str, location: &'a str, current: &Version) -> Result<Option<&'a str>> {
    let tag = location
        .strip_prefix(&format!("https://github.com/{repo}/releases/tag/"))
        .context("GitHub returned an unexpected release location.")?;
    let candidate = version(tag)?;
    Ok((candidate.pre.is_empty() && candidate.cmp_precedence(current).is_gt()).then_some(tag))
}

pub async fn check() -> Result<Option<Release>> {
    if !SUPPORTED {
        return Ok(None);
    }
    let repo = REPO.context("Missing release repository.")?;
    let current = version(VERSION)?;
    // Public release links do not consume the shared anonymous REST quota.
    let base = format!("https://github.com/{repo}/releases");
    let latest = client(Policy::none())?
        .head(format!("{base}/latest"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .context("Could not reach GitHub. Check your connection and try again.")?;
    let location = latest
        .headers()
        .get(reqwest::header::LOCATION)
        .filter(|_| latest.status().is_redirection())
        .context("GitHub did not return a latest release.")?
        .to_str()?;
    let Some(tag) = latest_tag(repo, location, &current)? else {
        return Ok(None);
    };
    let mut response = client(github_redirects())?
        .get(format!("{base}/download/{tag}/updates.json"))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .context("Could not download update details from GitHub.")?;
    ensure!(
        response.status() == StatusCode::OK,
        "GitHub could not provide release details. Try again later."
    );
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= MAX_METADATA - data.len(),
            "GitHub release details exceeded the size limit."
        );
        data.extend_from_slice(&chunk);
    }
    let metadata: Latest =
        serde_json::from_slice(&data).context("Could not read the release details from GitHub.")?;
    ensure!(
        metadata.tag_name == tag,
        "Update details do not match the latest release."
    );
    metadata.offer(repo, &current)
}

impl Release {
    pub async fn install(
        &self,
        cancel: CancellationToken,
        progress: watch::Sender<(u64, u64)>,
    ) -> Result<()> {
        ensure!(!cancel.is_cancelled(), "Update cancelled.");
        ensure!(SUPPORTED, "This build cannot update itself.");
        #[cfg(target_os = "linux")]
        let image = AppImage::open(
            std::env::var_os("APPIMAGE")
                .context("Open the Kohami AppImage to update it.")?
                .into(),
        )?;
        #[cfg(target_os = "linux")]
        let directory = image.path.parent().context("Invalid AppImage location.")?;
        #[cfg(not(target_os = "linux"))]
        let staging = tempfile::tempdir()?;
        #[cfg(not(target_os = "linux"))]
        let directory = staging.path();

        progress.send_replace((0, self.bytes));
        let file = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Update cancelled."),
            result = self.download(directory, &progress) => result?,
        };
        ensure!(!cancel.is_cancelled(), "Update cancelled.");
        #[cfg(target_os = "linux")]
        image.replace(file)?;
        #[cfg(windows)]
        launch_installer(staging, file)?;
        progress.send_replace((self.bytes, self.bytes));
        Ok(())
    }

    async fn download(
        &self,
        directory: &Path,
        progress: &watch::Sender<(u64, u64)>,
    ) -> Result<NamedTempFile> {
        let response = client(github_redirects())?
            .get(&self.url)
            .timeout(Duration::from_secs(60 * 30))
            .send()
            .await
            .context("Could not download Kohami. Check your connection and try again.")?;
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub could not send this update. Try again later."
        );
        ensure!(
            response
                .content_length()
                .is_none_or(|len| len == self.bytes),
            "The update size did not match the published release."
        );
        save_verified(
            directory,
            response.bytes_stream(),
            self.bytes,
            &self.sha256,
            progress,
        )
        .await
    }
}

pub(crate) async fn save_verified<B: AsRef<[u8]>>(
    directory: &Path,
    chunks: impl Stream<Item = reqwest::Result<B>>,
    bytes: u64,
    sha256: &str,
    progress: &watch::Sender<(u64, u64)>,
) -> Result<NamedTempFile> {
    let file = NamedTempFile::new_in(directory)
        .context("Could not save the download. Check the folder's permissions.")?;
    let mut writer = tokio::fs::File::from_std(file.as_file().try_clone()?);
    let mut hash = Sha256::new();
    let mut received = 0;
    let mut last_report = Instant::now();
    let mut chunks = std::pin::pin!(chunks);
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.context("The download stopped. Please try again.")?;
        let data = chunk.as_ref();
        received += data.len() as u64;
        ensure!(received <= bytes, "Download exceeded its published size.");
        hash.update(data);
        writer
            .write_all(data)
            .await
            .context("Could not save the download. Check your free space.")?;
        if last_report.elapsed() >= Duration::from_millis(50) {
            progress.send_replace((received, bytes));
            last_report = Instant::now();
        }
    }
    ensure!(received == bytes, "The download was incomplete.");
    progress.send_replace((received, bytes));
    ensure!(
        format!("{:x}", hash.finalize()) == sha256,
        "The download failed SHA-256 verification. Please try again."
    );
    writer.flush().await?;
    writer.sync_all().await?;
    Ok(file)
}

#[cfg(target_os = "linux")]
struct AppImage {
    path: std::path::PathBuf,
    original: std::fs::File,
}

#[cfg(target_os = "linux")]
impl AppImage {
    fn open(path: std::path::PathBuf) -> Result<Self> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};

        ensure!(path.is_absolute(), "Invalid AppImage location.");
        let mut original = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .context("Could not open the running Kohami AppImage.")?;
        let mut header = [0; 11];
        ensure!(
            original.metadata()?.is_file()
                && original.read_exact(&mut header).is_ok()
                && &header[..4] == b"\x7fELF"
                && &header[8..] == b"AI\x02",
            "The current file is not a Kohami AppImage."
        );
        Ok(Self { path, original })
    }

    fn replace(self, file: NamedTempFile) -> Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let original = self.original.metadata()?;
        let current = self.path.symlink_metadata()?;
        ensure!(
            (original.dev(), original.ino()) == (current.dev(), current.ino()),
            "The AppImage changed during the update. Restart Kohami and try again."
        );
        let mode = (original.mode() & 0o755) | 0o700;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.persist(self.path)
            .context("Could not replace the Kohami AppImage. Check the folder's permissions.")?;
        Ok(())
    }
}

#[cfg(windows)]
fn launch_installer(staging: tempfile::TempDir, file: NamedTempFile) -> Result<()> {
    let installer = staging.path().join(ASSET);
    drop(file.persist_noclobber(&installer)?);
    let mut child = tokio::process::Command::new(installer)
        .current_dir(staging.path())
        .spawn()
        .context("Could not start the Kohami installer.")?;
    // Inno Setup needs the original executable while the wizard is open.
    tokio::spawn(async move {
        let _ = child.wait().await;
        drop(staging);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    const REPOSITORY: &str = "owner/kohami";
    const PACKAGE: &[u8] = b"\x7fELF\x02\x01\x01\x00AI\x02new";

    fn latest(tag: &str) -> Latest {
        Latest {
            tag_name: tag.into(),
            prerelease: false,
            assets: vec![Asset {
                name: ASSET.into(),
                state: "uploaded".into(),
                browser_download_url: format!(
                    "https://github.com/{REPOSITORY}/releases/download/{tag}/{ASSET}"
                ),
                size: PACKAGE.len() as u64,
                digest: Some(format!("sha256:{:x}", Sha256::digest(PACKAGE))),
            }],
        }
    }

    #[test]
    fn offers_only_newer_stable_versions() -> Result<()> {
        let current = version("v1.9.0")?;
        for tag in ["1.8.9", "1.9.0", "v1.9.0+newbuild", "v1.10.0-rc.1"] {
            assert!(latest(tag).offer(REPOSITORY, &current)?.is_none());
        }
        let prefix = format!("https://github.com/{REPOSITORY}/releases/tag/");
        assert_eq!(
            latest_tag(REPOSITORY, &format!("{prefix}v1.10.0"), &current)?,
            Some("v1.10.0")
        );
        assert!(latest_tag(REPOSITORY, &format!("{prefix}v1.9.0"), &current)?.is_none());
        for invalid in [
            "https://github.com/other/kohami/releases/tag/v2.0.0",
            "https://github.com/owner/kohami/releases/tag/v2.0.0/other",
            "http://github.com/owner/kohami/releases/tag/v2.0.0",
        ] {
            assert!(latest_tag(REPOSITORY, invalid, &current).is_err());
        }
        let mut preview = latest("v1.10.0");
        preview.prerelease = true;
        assert!(preview.offer(REPOSITORY, &current)?.is_none());
        assert!(latest("v1.10.0").offer(REPOSITORY, &current)?.is_some());
        assert!(
            latest("1.9.0")
                .offer(REPOSITORY, &version("v1.9.0-beta.1")?)?
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn rejects_untrusted_or_incomplete_assets() -> Result<()> {
        let current = version("v1.0.0")?;
        for url in [
            format!("https://github.com/other/kohami/releases/download/v2.0.0/{ASSET}"),
            format!("https://github.com/{REPOSITORY}/releases/download/v1.0.0/{ASSET}"),
            format!("https://github.com/{REPOSITORY}/releases/download/v2.0.0/other.exe"),
        ] {
            let mut release = latest("v2.0.0");
            release.assets[0].browser_download_url = url;
            assert!(release.offer(REPOSITORY, &current).is_err());
        }
        for digest in [
            None,
            Some("sha256:bad".into()),
            Some(format!("sha256:{}", "z".repeat(64))),
        ] {
            let mut release = latest("v2.0.0");
            release.assets[0].digest = digest;
            assert!(release.offer(REPOSITORY, &current).is_err());
        }
        let mut oversized = latest("v2.0.0");
        oversized.assets[0].size = MAX_DOWNLOAD + 1;
        assert!(oversized.offer(REPOSITORY, &current).is_err());
        Ok(())
    }

    #[test]
    fn rejects_redirects_off_the_release_cdn() -> Result<()> {
        assert!(github_asset_host(&Url::parse(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1"
        )?));
        for url in [
            "http://objects.githubusercontent.com/",
            "https://objects.githubusercontent.com.attacker.example/",
            "https://objects.githubusercontent.com@attacker.example/",
            "https://objects.githubusercontent.com:8443/",
            "https://github.com/",
        ] {
            assert!(!github_asset_host(&Url::parse(url)?));
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_downloads_leave_no_installable_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let release = latest("v2.0.0")
            .offer(REPOSITORY, &version("1.0.0")?)?
            .unwrap();
        let (progress, _) = watch::channel((0, 0));
        for tail in [b"".as_slice(), b"bad", b"oversize"] {
            let chunks = stream::iter([Ok(&PACKAGE[..PACKAGE.len() - 3]), Ok(tail)]);
            assert!(
                save_verified(
                    dir.path(),
                    chunks,
                    release.bytes,
                    &release.sha256,
                    &progress
                )
                .await
                .is_err()
            );
            assert!(dir.path().read_dir()?.next().is_none());
        }
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = release.install(cancel, progress).await.unwrap_err();
        assert_eq!(error.to_string(), "Update cancelled.");
        Ok(())
    }

    #[tokio::test]
    async fn reports_verified_bytes_and_cleans_up_an_interrupted_stream() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bytes = PACKAGE.len() as u64;
        let digest = format!("{:x}", Sha256::digest(PACKAGE));
        let (progress, _) = watch::channel((0, bytes));
        let chunks = stream::iter([Ok(&PACKAGE[..4]), Ok(&PACKAGE[4..])]);
        let file = save_verified(dir.path(), chunks, bytes, &digest, &progress).await?;
        assert_eq!(*progress.borrow(), (bytes, bytes));
        assert_eq!(std::fs::read(file.path())?, PACKAGE);
        drop(file);

        // Cancel once the writer has consumed a chunk, while it awaits the next.
        let cancel = CancellationToken::new();
        let chunks = stream::iter([Ok(&PACKAGE[..4])]).chain(stream::once(async {
            cancel.cancel();
            std::future::pending().await
        }));
        tokio::select! {
            _ = cancel.cancelled() => {}
            result = save_verified(dir.path(), chunks, bytes, &digest, &progress) => {
                panic!("An interrupted stream must not finish: {result:?}");
            }
        }
        assert!(dir.path().read_dir()?.next().is_none());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn replaces_only_the_original_image_and_preserves_executability() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("renamed.AppImage");
        let old = b"\x7fELF\x02\x01\x01\x00AI\x02old";
        std::fs::write(&path, old)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        let link = dir.path().join("link");
        symlink(&path, &link)?;
        assert!(AppImage::open(link).is_err());
        let first = AppImage::open(path.clone())?;
        let concurrent = AppImage::open(path.clone())?;
        let release = latest("v2.0.0")
            .offer(REPOSITORY, &version("1.0.0")?)?
            .unwrap();
        let (progress, _) = watch::channel((0, 0));
        let chunks = stream::iter([Ok(&PACKAGE[..4]), Ok(&PACKAGE[4..])]);
        let verified = save_verified(
            dir.path(),
            chunks,
            release.bytes,
            &release.sha256,
            &progress,
        )
        .await?;
        assert_eq!(std::fs::read(&path)?, old);
        first.replace(verified)?;
        assert!(
            concurrent
                .replace(NamedTempFile::new_in(dir.path())?)
                .is_err()
        );
        assert_eq!(std::fs::read(&path)?, PACKAGE);
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o755);
        Ok(())
    }
}
