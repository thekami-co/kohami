use std::io::{self, BufRead, Read, Write};

use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::json;
use transcribe_cpp::{
    Backend, BackendMask, DeviceType, Error, Model, ModelOptions, RunOptions, Session,
};

use super::{
    audio::{MAX_SAMPLES, RATE},
    compute::{self, Compute, ComputeReport},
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

fn device(kind: &str, ty: DeviceType) -> Compute {
    match (ty, kind) {
        (DeviceType::Gpu | DeviceType::Igpu, "vulkan") => Compute::Vulkan,
        (DeviceType::Gpu | DeviceType::Igpu, "metal") => Compute::Metal,
        _ if cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_arch = "x86_64",
                any(target_os = "linux", target_os = "windows")
            )
        )) || compute::forced() =>
        {
            Compute::CpuFallback
        }
        _ => Compute::Cpu,
    }
}

fn transcribe(
    slot: &mut Option<Session>,
    pcm: &[u8],
) -> transcribe_cpp::Result<(String, Option<Compute>)> {
    let session = slot
        .as_mut()
        .ok_or_else(|| Error::InvalidArgument("No model".into()))?;
    if pcm.len() <= 512 {
        return Ok((String::new(), None));
    }
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
        .collect();
    let options = RunOptions::default();
    let result = match session.run(&samples, &options) {
        Err(Error::Backend(_) | Error::OutOfMemory(_) | Error::Other(_))
            if matches!(
                session.model().device()?.device_type,
                DeviceType::Gpu | DeviceType::Igpu
            ) =>
        {
            if compute::diagnostics() {
                eprintln!("stage=dictation provider=auto reason=runtime");
            }
            drop(slot.take());
            slot.insert(open(Backend::Cpu)?).run(&samples, &options)?
        }
        other => other?,
    };
    let actual = slot
        .as_ref()
        .expect("successful session")
        .model()
        .device()?;
    Ok((result.text, Some(device(&actual.kind, actual.device_type))))
}

// The parent starts this process in the verified model directory. Only framed
// requests cross stdin; no paths, plugins or download URLs come from the wire.
pub(crate) fn serve() -> Result<()> {
    transcribe_cpp::disable_logging();
    let forced = compute::forced();
    if forced {
        transcribe_cpp::init_backends_with(
            None::<&std::path::Path>,
            BackendMask::for_backend(Backend::Cpu),
        )?;
    } else if std::env::var_os("GGML_BACKEND_PATH").is_some() {
        // ggml honors this extra path even when passed an explicit search directory.
        transcribe_cpp::init_backends_with(
            None::<&std::path::Path>,
            BackendMask::CPU | BackendMask::VULKAN | BackendMask::METAL,
        )?;
    } else {
        transcribe_cpp::init_backends_default()?;
    }
    if compute::diagnostics() {
        let reason = if forced {
            "forced_cpu"
        } else if transcribe_cpp::devices()
            .iter()
            .any(|d| matches!(d.device_type, DeviceType::Gpu | DeviceType::Igpu))
        {
            "adapter"
        } else {
            "no_adapter"
        };
        let provider = if cfg!(target_os = "macos") {
            "metal"
        } else {
            "vulkan"
        };
        eprintln!("stage=dictation provider={provider} reason={reason}");
    }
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
                let model = if forced {
                    open(Backend::Cpu)
                } else {
                    open(Backend::Auto).or_else(|error| match error {
                        Error::Backend(_) | Error::OutOfMemory(_) => {
                            if compute::diagnostics() {
                                eprintln!("stage=dictation provider=auto reason=load");
                            }
                            open(Backend::Cpu)
                        }
                        _ if cfg!(all(target_os = "macos", target_arch = "aarch64")) => {
                            open(Backend::Cpu)
                        }
                        _ => Err(error),
                    })
                };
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
                match transcribe(&mut session, &buffer) {
                    Ok((text, input)) => {
                        let mut header =
                            json!({"id": id, "op": "transcript", "bytes": 0, "text": text.trim()});
                        if let Some(input) = input {
                            header["compute"] = json!(ComputeReport::Dictation { input });
                        }
                        header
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrated_and_discrete_input_are_both_accelerated() {
        for ty in [DeviceType::Gpu, DeviceType::Igpu] {
            assert_eq!(device("vulkan", ty), Compute::Vulkan);
            assert_eq!(device("metal", ty), Compute::Metal);
        }
        assert!(matches!(
            device("vulkan", DeviceType::Cpu),
            Compute::Cpu | Compute::CpuFallback
        ));
    }
}
