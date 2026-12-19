//! Measure the production voice workers without opening the UI, audio devices or network.
mod graphics;
mod memory;
mod monitor;
mod output;
mod quality;

use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

use super::{
    CustomVoice, Pack, RvcTuning, Voice, audio, compute, library,
    worker::{MeasuredSpeech, Worker},
};
use crate::store;
use monitor::Monitor;
use quality::Signal;

// Fixed Supertonic F1 synthesis, mono signed little-endian PCM16 at 16 kHz.
const FIXTURE: &[u8] = include_bytes!("../../voice/benchmark.pcm");
const PHRASE: &str = "The train leaves at seven. Please meet me by the old bridge.";

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> Result<()> {
    #[cfg(all(windows, not(debug_assertions)))]
    {
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        // Release builds are GUI executables. Preserve a redirected stdout.
        unsafe {
            if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
    let output = output::Output::parse(args)?;
    let file = output.file()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if !output.json {
        eprintln!("Measuring graphics, dictation and speech…");
    }
    let report = benchmark(&runtime, store::data_dir()?);
    if let (Some(mut file), Some(path)) = (file, &output.path) {
        serde_json::to_writer_pretty(file.as_file_mut(), &report)?;
        file.persist_noclobber(path)
            .context("Cannot save benchmark report")?;
    }
    let mut stdout = io::stdout().lock();
    output.print(&mut stdout, &report)?;
    stdout.flush()?;
    Ok(())
}

fn benchmark(runtime: &Runtime, dir: PathBuf) -> Value {
    let probe = graphics::Probe::new().ok();
    let adapter = probe.as_ref().map(graphics::Probe::info);
    let mut monitor = Monitor::new(probe);
    let voice = Voice::new(dir.clone());
    let mut stages = serde_json::Map::new();
    for stage in Stage::ALL {
        let name = stage.name();
        let result = match stage.prepare(&voice, &dir) {
            Ok(custom) => stage.measure(runtime, &mut monitor, &voice, custom),
            Err(reason) => json!({"status":"skipped", "reason":reason}),
        };
        stages.insert(name.into(), result);
    }
    // Allowlist only benchmark data. In particular, neither the voice config
    // nor raw worker errors (which can include absolute paths) cross this boundary.
    json!({
        "schema_version":1,
        "kohami_version":env!("CARGO_PKG_VERSION"),
        "debug_build":cfg!(debug_assertions),
        "os":std::env::consts::OS,
        "os_version":sysinfo::System::long_os_version(),
        "kernel_version":sysinfo::System::kernel_version(),
        "arch":std::env::consts::ARCH,
        "cpu_forced":compute::forced(),
        "graphics_probe":{"adapter":adapter,"idle_frames":monitor.idle,"target_hz":60},
        "voice":stages,
    })
}

#[derive(Clone, Copy)]
enum Stage {
    Dictation,
    Supertonic,
    Rvc,
}

type Selected = Option<(CustomVoice, RvcTuning)>;

impl Stage {
    const ALL: [Self; 3] = [Self::Dictation, Self::Supertonic, Self::Rvc];

    fn name(self) -> &'static str {
        match self {
            Self::Dictation => "dictation",
            Self::Supertonic => "supertonic",
            Self::Rvc => "rvc",
        }
    }

    fn prepare(self, voice: &Voice, dir: &Path) -> Result<Selected, &'static str> {
        match self {
            Self::Dictation if !voice.dictation_ready() => Err("voice_input_not_installed"),
            Self::Dictation => Ok(None),
            _ if !voice.ready(Pack::Supertonic) => Err("spoken_replies_not_installed"),
            Self::Supertonic => Ok(None),
            Self::Rvc if !voice.ready(Pack::Rvc) => Err("custom_voice_support_not_installed"),
            Self::Rvc => {
                let (path, tuning) = store::selected_voice(dir)
                    .map_err(|_| "voice_settings_unavailable")?
                    .ok_or("no_custom_voice_selected")?;
                let root = library::model_folder().map_err(|_| "voice_library_unavailable")?;
                let selected = library::resolve(&root, Path::new(&path))
                    .ok_or("selected_voice_unavailable")?;
                Ok(Some((selected, tuning)))
            }
        }
    }

    fn measure(
        self,
        rt: &Runtime,
        monitor: &mut Monitor,
        voice: &Voice,
        custom: Selected,
    ) -> Value {
        let cancel = CancellationToken::new();
        let start = Instant::now();
        let loaded = match self {
            Self::Dictation => rt.block_on(voice.dictation_worker(&cancel)),
            _ => rt.block_on(voice.worker_with_cancel(custom, &cancel)),
        };
        let load_ms = start.elapsed().as_secs_f64() * 1000.0;
        let Ok(worker) = loaded else {
            return json!({"status":"failed","reason":"worker_load_failed","load_ms":load_ms});
        };
        let mut data = json!({"status":"ok","load_ms":load_ms});
        let mut cold: Option<Signal> = None;
        for trial in ["cold", "warm"] {
            let result = match self {
                Self::Dictation => dictation(rt, monitor, voice, &worker, &cancel),
                _ => speech(rt, monitor, &worker, &cancel),
            };
            let Ok((run, signal)) = result else {
                data["status"] = "failed".into();
                data["reason"] = format!("{trial}_inference_failed").into();
                break;
            };
            data[trial] = run;
            if let Some(signal) = signal {
                data[trial]["signal"] = json!(signal);
                if let Some(reference) = &cold {
                    data["consistency"] = json!(reference.compare(&signal));
                } else {
                    cold = Some(signal);
                }
            }
        }
        rt.block_on(worker.shutdown());
        data
    }
}

fn dictation(
    rt: &Runtime,
    monitor: &mut Monitor,
    voice: &Voice,
    worker: &Worker,
    cancel: &CancellationToken,
) -> Result<(Value, Option<Signal>)> {
    let samples = FIXTURE
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    let (text, metrics) =
        monitor.during(worker, || rt.block_on(worker.transcribe(samples, cancel)));
    let text = text?;
    let compute = voice
        .subscribe_compute()
        .borrow()
        .input
        .context("Missing dictation device")?;
    let duration = FIXTURE.len() as f64 * 500.0 / f64::from(audio::RATE);
    Ok((
        json!({
            "metrics":metrics, "compute":compute, "audio_ms":duration,
            "real_time_factor":metrics.elapsed_ms / duration,
            "matches_reference":quality::matches_phrase(&text),
        }),
        None,
    ))
}

fn speech(
    rt: &Runtime,
    monitor: &mut Monitor,
    worker: &Worker,
    cancel: &CancellationToken,
) -> Result<(Value, Option<Signal>)> {
    let (output, metrics) = monitor.during(worker, || {
        rt.block_on(worker.measure_speech(PHRASE, cancel))
    });
    let MeasuredSpeech {
        rate,
        pcm,
        output,
        rvc,
        rvc_us,
    } = output?;
    let signal = Signal::measure(rate, &pcm);
    let mut run = json!({
        "metrics":metrics, "compute":rvc.unwrap_or(output),
        "real_time_factor":metrics.elapsed_ms / signal.duration_ms,
    });
    if let Some(us) = rvc_us {
        run["supertonic_compute"] = json!(output);
        run["rvc_ms"] = (us as f64 / 1000.0).into();
    }
    Ok((run, Some(signal)))
}
