use std::io::{self, BufRead, Read, Write};

use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::json;
use transcribe_cpp::{Backend, DeviceType, Model, ModelOptions, RunOptions, Session};

use super::{
    audio::{MAX_SAMPLES, RATE},
    worker::MAX_HEADER,
};

pub(crate) const WORKER_ARG: &str = "--dictation-worker";
pub(super) const MODEL: &str = "parakeet-tdt-0.6b-v3-Q5_K_M.gguf";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Load {
        id: u64,
        bytes: usize,
    },
    Transcribe {
        id: u64,
        bytes: usize,
        sample_rate: u32,
    },
}

fn open(backend: Backend) -> transcribe_cpp::Result<Session> {
    Model::load_with(
        MODEL,
        &ModelOptions {
            backend,
            ..Default::default()
        },
    )?
    .session()
}

fn transcribe(session: &mut Session, pcm: &[u8]) -> transcribe_cpp::Result<String> {
    if pcm.len() <= 512 {
        return Ok(String::new());
    }
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
        .collect();
    let options = RunOptions::default();
    let result = match session.run(&samples, &options) {
        Err(_) if session.model().device()?.device_type != DeviceType::Cpu => {
            // Retry this same recording on CPU and keep that session for later turns.
            *session = open(Backend::Cpu)?;
            session.run(&samples, &options)?
        }
        other => other?,
    };
    Ok(result.text)
}

// The parent starts this process in the verified model directory. Only framed
// requests cross stdin; no paths, plugins or download URLs come from the wire.
pub(crate) fn serve() -> Result<()> {
    transcribe_cpp::disable_logging();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut session = None;
    let mut buffer = Vec::new();
    while !input.fill_buf()?.is_empty() {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        ensure!(
            (1..=MAX_HEADER).contains(&size),
            "Invalid dictation header size"
        );
        buffer.resize(size, 0);
        input.read_exact(&mut buffer)?;
        let response = match serde_json::from_slice::<Request>(&buffer)? {
            Request::Load { id, bytes: 0 } if session.is_none() => {
                let model = open(Backend::Auto).or_else(|error| {
                    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                        open(Backend::Cpu)
                    } else {
                        Err(error)
                    }
                });
                match model {
                    Ok(loaded) => {
                        session = Some(loaded);
                        json!({"id": id, "op": "ready", "bytes": 0})
                    }
                    Err(_) => json!({"id": id, "op": "error", "bytes": 0,
                        "message": "Couldn’t load voice input. Repair it in Voice & audio settings."}),
                }
            }
            Request::Transcribe {
                id,
                bytes,
                sample_rate: RATE,
            } if bytes <= MAX_SAMPLES * 2 && bytes.is_multiple_of(2) => {
                buffer.resize(bytes, 0);
                input.read_exact(&mut buffer)?;
                match session.as_mut().map(|s| transcribe(s, &buffer)) {
                    Some(Ok(text)) => {
                        json!({"id": id, "op": "transcript", "bytes": 0, "text": text.trim()})
                    }
                    _ => json!({"id": id, "op": "error", "bytes": 0,
                        "message": "Couldn’t transcribe this recording. Try again."}),
                }
            }
            _ => anyhow::bail!("Invalid dictation request"),
        };
        let reply = serde_json::to_vec(&response)?;
        output.write_all(&u32::try_from(reply.len())?.to_le_bytes())?;
        output.write_all(&reply)?;
        output.flush()?;
    }
    Ok(())
}
