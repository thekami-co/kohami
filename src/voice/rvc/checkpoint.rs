use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

#[derive(Deserialize, Serialize)]
pub(super) struct Checkpoint {
    // A cache entry never gets to choose which file the runtime opens.
    #[serde(skip)]
    pub(super) path: PathBuf,
    pub(super) rate: u32,
    pub(super) width: usize,
    pub(super) pitch: bool,
    pub(super) channels: usize,
    pub(super) decoder_context: usize,
}

impl Checkpoint {
    pub(super) fn conditioning(&self) -> PathBuf {
        self.path.with_extension("conditioning.onnx")
    }
}

#[derive(Deserialize, Serialize)]
struct Entry {
    checkpoint: Checkpoint,
    sha256: String,
}

pub(super) fn import(model: &Path, cache: &Path) -> Result<Checkpoint> {
    ensure!(
        model
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pth")),
        "Choose an RVC WebUI v1 or v2 inference .pth file."
    );
    let source =
        File::open(model).with_context(|| format!("Could not open {}", model.display()))?;
    let metadata = source.metadata()?;
    ensure!(metadata.is_file(), "Choose an RVC checkpoint file.");
    ensure!(
        metadata.len() <= vc_convert::MAX_PTH_BYTES,
        "RVC checkpoint is too large."
    );

    // Hash exactly the snapshot we convert, even if the source is replaced mid-import.
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    source
        .take(vc_convert::MAX_PTH_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= vc_convert::MAX_PTH_BYTES,
        "RVC checkpoint is too large."
    );
    let key = Sha256::new()
        .chain_update(vc_convert::VERSION)
        .chain_update([0])
        .chain_update(&bytes)
        .finalize();
    let path = cache.join(format!("{key:x}.onnx"));
    if let Some(hit) = cached(&path, &key) {
        return Ok(hit);
    }

    let graph = vc_convert::convert(&bytes).context("Could not import RVC WebUI checkpoint")?;
    drop(bytes);
    let checkpoint = Checkpoint {
        path,
        rate: graph.rate,
        width: graph.width,
        pitch: graph.pitch,
        channels: graph.channels,
        decoder_context: graph.decoder_context,
    };
    let digest = entry_hash(&key, &checkpoint)?
        .chain_update((graph.conditioning.len() as u64).to_le_bytes())
        .chain_update(&graph.conditioning)
        .chain_update(&graph.decoder)
        .finalize();
    let entry = Entry {
        checkpoint,
        sha256: format!("{digest:x}"),
    };

    // Publish the manifest last. Concurrent imports can only publish complete
    // files; a crash, truncation or mismatched pair becomes a cache miss.
    fs::create_dir_all(cache).context("Could not create the RVC cache")?;
    let path = &entry.checkpoint.path;
    publish(cache, &entry.checkpoint.conditioning(), &graph.conditioning)?;
    publish(cache, path, &graph.decoder)?;
    publish(
        cache,
        &path.with_extension("json"),
        &serde_json::to_vec(&entry)?,
    )?;
    Ok(entry.checkpoint)
}

fn entry_hash(key: &[u8], checkpoint: &Checkpoint) -> Result<Sha256> {
    let mut hash = Sha256::new().chain_update(key);
    serde_json::to_writer(&mut hash, checkpoint)?;
    Ok(hash)
}

fn cached(path: &Path, key: &[u8]) -> Option<Checkpoint> {
    let manifest = path.with_extension("json");
    let metadata = manifest.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 1024 || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut entry: Entry = serde_json::from_slice(&fs::read(manifest).ok()?).ok()?;
    entry.checkpoint.path = path.to_owned();
    let conditioning = entry.checkpoint.conditioning();
    let metadata = conditioning.symlink_metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut hash = entry_hash(key, &entry.checkpoint)
        .ok()?
        .chain_update(metadata.len().to_le_bytes());
    io::copy(&mut File::open(conditioning).ok()?, &mut hash).ok()?;
    io::copy(&mut File::open(path).ok()?, &mut hash).ok()?;
    if format!("{:x}", hash.finalize()) != entry.sha256 {
        return None;
    }
    Some(entry.checkpoint)
}

fn publish(cache: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(cache)?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("Could not cache {}", path.display()))?;
    Ok(())
}
