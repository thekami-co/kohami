//! Bounded PTH ZIP access. ZIP/ZIP64 structure and CRC validation belong to `zip`,
//! not a second parser here. Only requested entries are inflated, never extracted.
use std::io::{Cursor, Read};

use ::zip::CompressionMethod;
use anyhow::{anyhow, bail, Context, Result};

// These bound archive I/O, not subsequent pickle objects, widened tensors or ONNX
// graphs. Keep the file and in-memory entry points on the same input limit.
#[derive(Clone, Copy)]
struct Limits {
    input: u64,
    entries: usize,
    total: u64,
    entry: u64,
    pickle: u64,
}
const LIMITS: Limits = Limits {
    input: crate::MAX_PTH_BYTES,
    entries: 100_000,
    total: crate::MAX_PTH_BYTES,
    entry: 256 * 1024 * 1024,
    pickle: 8 * 1024 * 1024,
};

/// Do not reserve using untrusted metadata or use unbounded read_to_end. Probe
/// one byte beyond the remaining budget to distinguish exact EOF from overflow.
fn read_bounded(reader: &mut impl Read, limit: u64, consumed: &mut u64) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let remaining = limit.saturating_sub(out.len() as u64);
        let want = remaining.saturating_add(1).min(buf.len() as u64) as usize;
        let n = match reader.read(&mut buf[..want]) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Ok(out);
        }
        *consumed = consumed
            .checked_add(n as u64)
            .ok_or_else(|| anyhow!("read size overflow"))?;
        if n as u64 > remaining {
            bail!("read exceeds limit of {limit} bytes");
        }
        out.try_reserve(n)
            .context("unable to allocate read buffer")?;
        out.extend_from_slice(&buf[..n]);
    }
}

pub(crate) struct ZipArchive<'a> {
    inner: ::zip::ZipArchive<Cursor<&'a [u8]>>,
    limits: Limits,
    consumed: u64,
}
impl<'a> ZipArchive<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        Self::with_limits(data, LIMITS)
    }

    fn with_limits(data: &'a [u8], limits: Limits) -> Result<Self> {
        if data.len() as u64 > limits.input {
            bail!("PTH input exceeds limit of {} bytes", limits.input);
        }
        let mut inner =
            ::zip::ZipArchive::new(Cursor::new(data)).context("invalid PTH ZIP archive")?;
        if inner.len() > limits.entries {
            bail!("ZIP entry count exceeds limit of {}", limits.entries);
        }
        let mut total = 0u64;
        for i in 0..inner.len() {
            // Raw access inspects metadata without inflating even unused entries.
            let file = inner
                .by_index_raw(i)
                .context("invalid ZIP entry metadata")?;
            if file.size() > limits.entry {
                bail!(
                    "ZIP entry {} exceeds limit of {} bytes",
                    file.name(),
                    limits.entry
                );
            }
            total = total
                .checked_add(file.size())
                .ok_or_else(|| anyhow!("ZIP declared size overflow at entry {i}"))?;
            if total > limits.total {
                bail!(
                    "ZIP declared total exceeds limit of {} bytes at {}",
                    limits.total,
                    file.name()
                );
            }
        }
        Ok(Self {
            inner,
            limits,
            consumed: 0,
        })
    }
    pub fn entry_names(&self) -> impl Iterator<Item = &str> {
        self.inner.file_names()
    }
    pub fn has_entry(&self, name: &str) -> bool {
        self.inner.index_for_name(name).is_some()
    }
    pub fn read_pickle(&mut self, name: &str) -> Result<Vec<u8>> {
        self.read_entry(name, self.limits.pickle.min(self.limits.entry))
    }
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        self.read_entry(name, self.limits.entry)
    }
    fn read_entry(&mut self, name: &str, entry_limit: u64) -> Result<Vec<u8>> {
        let mut read = || -> Result<Vec<u8>> {
            let index = self
                .inner
                .index_for_name(name)
                .ok_or_else(|| anyhow!("entry not found"))?;
            {
                let file = self.inner.by_index_raw(index)?;
                if file.encrypted() {
                    bail!("encrypted entries are unsupported");
                }
                if !matches!(
                    file.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                ) {
                    bail!(
                        "unsupported ZIP compression method {:?}",
                        file.compression()
                    );
                }
            }
            let mut file = self.inner.by_index(index)?;
            let remaining = self
                .limits
                .total
                .checked_sub(self.consumed)
                .ok_or_else(|| anyhow!("ZIP cumulative read limit exceeded"))?;
            let limit = entry_limit.min(remaining);
            if file.size() > limit {
                bail!("declared size exceeds entry or remaining cumulative limit of {limit} bytes");
            }
            let expected = file.size();
            // Read through EOF so zip's CRC check executes. Include repeated reads
            // in the budget; storage references must not bypass the archive cap.
            let out = read_bounded(&mut file, limit, &mut self.consumed)?;
            if out.len() as u64 != expected {
                bail!("ZIP size mismatch: read {}, expected {expected}", out.len());
            }
            Ok(out)
        };
        read().with_context(|| format!("failed to read ZIP entry {name}"))
    }
}
