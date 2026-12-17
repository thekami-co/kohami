//! WebUI inference subset of shirohata/vc-rs, crates/vc-convert at
//! a396451a4e1330323f060f8f217bd315dc7db830 (MIT, see LICENSE).
//! Kohami uses standard HiFi-GAN, with or without NSF, for both RVC
//! versions. No streaming, alternate vocoders or checkpoint code execution.

mod checkpoint;
mod graph;
mod onnx;
mod pickle;
mod tensor;
mod torch;
mod zip;

use anyhow::Result;

/// Part of the cache key. Bump the crate version when the emitted graph changes.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_PTH_BYTES: u64 = 512 * 1024 * 1024;

pub struct Conversion {
    pub bytes: Vec<u8>,
    pub rate: u32,
    pub width: usize,
    pub pitch: bool,
    pub channels: usize,
}

pub fn convert(pth: &[u8]) -> Result<Conversion> {
    let checkpoint = checkpoint::parse_pth(pth)?;
    let graph = graph::synthesizer::build_model(&checkpoint)?;
    let mut conversion = Conversion {
        bytes: Vec::new(),
        rate: checkpoint.config.sr,
        width: checkpoint.version.hidden_dim(),
        pitch: checkpoint.use_f0,
        channels: checkpoint.config.inter_channels,
    };
    drop(checkpoint);
    conversion.bytes = onnx::writer::serialize(&graph);
    Ok(conversion)
}
