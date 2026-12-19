use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{
    RvcTuning,
    audio::{MAX_SAMPLES, Playback, RATE},
    compute::{self, Compute, ComputeReport, ComputeStatus, Sessions, Stage},
    rvc::Conversion,
    supertonic::Supertonic,
};

pub(super) const MAX_HEADER: usize = 1024 * 1024;
const MAX_AUDIO: usize = 16 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(120);
pub(crate) const SPEECH_ARG: &str = "--speech-worker";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomVoice {
    pub model: PathBuf,
    pub index: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WorkerConfig {
    Rvc {
        models: PathBuf,
        assets: PathBuf,
        custom: Option<(CustomVoice, RvcTuning)>,
    },
    Supertonic {
        models: PathBuf,
    },
}

impl WorkerConfig {
    fn models(&self) -> &Path {
        match self {
            Self::Rvc { models, .. } | Self::Supertonic { models } => models,
        }
    }
}

pub(super) fn validate_path(path: &Path, extension: &str) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path.to_str().is_some()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension)),
        "Choose a local .{extension} voice file."
    );
    Ok(())
}

struct Speech {
    config: WorkerConfig,
    base: Stage<Supertonic>,
    conversion: Option<Stage<Conversion>>,
}

impl WorkerConfig {
    fn conversion(&self, sessions: &mut Sessions) -> Result<Option<Conversion>> {
        match self {
            Self::Supertonic { .. } => Ok(None),
            Self::Rvc { assets, custom, .. } => Conversion::load(assets, custom.clone(), sessions),
        }
    }
}

impl Speech {
    fn load(config: WorkerConfig) -> Result<Self> {
        let auto = !compute::forced();
        let custom_voice = matches!(
            config,
            WorkerConfig::Rvc {
                custom: Some(_),
                ..
            }
        );
        let mut output = Sessions::new(auto, custom_voice);
        let base = Stage::new(Supertonic::load(config.models(), &mut output)?, output);
        let mut rvc = Sessions::new(auto, custom_voice);
        let conversion = config
            .conversion(&mut rvc)?
            .map(|model| Stage::new(model, rvc));
        Ok(Self {
            config,
            base,
            conversion,
        })
    }

    fn speak(&mut self, text: &str, measure: bool) -> Result<(u32, Vec<f32>, Option<u64>)> {
        ensure!(text.len() <= MAX_HEADER / 8, "Speech segment is too long.");
        let (rate, samples) = self.base.run(
            "output",
            |_| Ok(()),
            |model| model.speak(text),
            |sessions| Supertonic::load(self.config.models(), sessions),
        )?;
        let Some(rvc) = &mut self.conversion else {
            return Ok((rate, samples, None));
        };
        let start = measure.then(Instant::now);
        let samples = super::audio::resample_input(samples, rate)?;
        let (rate, samples) = rvc.run(
            "rvc",
            Conversion::check,
            |model| model.convert(&samples),
            |sessions| {
                self.config
                    .conversion(sessions)?
                    .context("Custom voice unavailable.")
            },
        )?;
        let rvc_us = start.map(|t| t.elapsed().as_micros() as u64);
        Ok((rate, samples, rvc_us))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum SpeechRequest {
    Load {
        id: u64,
        bytes: usize,
        config: WorkerConfig,
    },
    Speak {
        id: u64,
        bytes: usize,
        text: String,
        #[serde(default)]
        measure: bool,
    },
}

fn send(output: &mut impl std::io::Write, header: Value) -> Result<()> {
    let bytes = serde_json::to_vec(&header)?;
    output.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
    output.write_all(&bytes)?;
    Ok(())
}

pub(crate) fn serve() -> Result<()> {
    use std::io::{self, BufRead, Read, Write};
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut speech = None;
    let mut buffer = Vec::new();
    while !input.fill_buf()?.is_empty() {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let size = u32::from_le_bytes(size) as usize;
        ensure!(
            (1..=MAX_HEADER).contains(&size),
            "Invalid speech request size"
        );
        buffer.resize(size, 0);
        input.read_exact(&mut buffer)?;
        let (id, result) = match serde_json::from_slice::<SpeechRequest>(&buffer)? {
            SpeechRequest::Load {
                id,
                bytes: 0,
                config,
            } if speech.is_none() => (
                id,
                Speech::load(config).map(|loaded| {
                    speech = Some(loaded);
                    None
                }),
            ),
            SpeechRequest::Speak {
                id,
                bytes: 0,
                text,
                measure,
            } => {
                let worker = speech.as_mut().context("Voice not loaded")?;
                (
                    id,
                    worker.speak(&text, measure).map(|(rate, samples, rvc_us)| {
                        let report = ComputeReport::Speech {
                            output: worker.base.sessions.device(),
                            rvc: worker
                                .conversion
                                .as_ref()
                                .map(|stage| stage.sessions.device()),
                        };
                        Some((rate, samples, report, rvc_us))
                    }),
                )
            }
            _ => bail!("Invalid speech request"),
        };
        let header = match result {
            Ok(None) => json!({"id": id, "op": "ready", "bytes": 0}),
            Ok(Some((rate, samples, report, rvc_us))) => {
                ensure!(
                    (1..=MAX_AUDIO / 2).contains(&samples.len()),
                    "Invalid speech length"
                );
                send(
                    &mut output,
                    json!({"id": id, "op": "audio", "bytes": samples.len()*2, "sample_rate":rate}),
                )?;
                for sample in samples {
                    output.write_all(&super::audio::pcm(sample).to_le_bytes())?;
                }
                let mut done = json!({"id": id, "op": "done", "bytes": 0, "compute":report});
                if let Some(us) = rvc_us {
                    done["rvc_us"] = us.into();
                }
                done
            }
            Err(error) => {
                let mut message = error.to_string();
                message.truncate(message.floor_char_boundary(512));
                json!({"id": id, "op":"error", "bytes": 0, "message":message})
            }
        };
        send(&mut output, header)?;
        output.flush()?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct Worker(Arc<WorkerHandle>);

struct WorkerHandle {
    pid: Arc<AtomicU32>,
    compute: watch::Sender<ComputeStatus>,
    custom: Option<(CustomVoice, RvcTuning)>,
    tx: mpsc::Sender<Request>,
    stop: CancellationToken,
    exited: CancellationToken,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Op {
    Load,
    Transcribe,
    Speak,
}

#[derive(Serialize)]
struct RequestHeader<'a> {
    id: u64,
    op: Op,
    bytes: usize,
    #[serde(flatten)]
    fields: &'a Value,
}

struct Request {
    op: Op,
    fields: Value,
    pcm: Vec<u8>,
    cancel: CancellationToken,
    responses: mpsc::Sender<Result<Response>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResponseOp {
    Ready,
    Transcript,
    Audio,
    Done,
    Error,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponseHeader {
    id: u64,
    op: ResponseOp,
    bytes: usize,
    text: Option<String>,
    sample_rate: Option<u32>,
    message: Option<String>,
    #[serde(default, deserialize_with = "present_report")]
    compute: Option<ComputeReport>,
    rvc_us: Option<u64>,
}

fn present_report<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ComputeReport>, D::Error> {
    ComputeReport::deserialize(d).map(Some)
}

enum Response {
    Ready,
    Transcript(String, Option<ComputeReport>),
    Audio { rate: u32, pcm: Vec<u8> },
    Done(ComputeReport, Option<u64>),
    Error(String),
}

pub(super) struct MeasuredSpeech {
    pub rate: u32,
    pub pcm: Vec<u8>,
    pub output: Compute,
    pub rvc: Option<Compute>,
    pub rvc_us: Option<u64>,
}

struct Process {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl Process {
    fn spawn(cmd: &mut Command) -> Result<Self> {
        let mut child = cmd
            .spawn()
            .context("Could not start the private voice runtime. Repair voice and retry.")?;
        let input = child
            .stdin
            .take()
            .context("Voice worker stdin is unavailable")?;
        let output = child
            .stdout
            .take()
            .context("Voice worker stdout is unavailable")?;
        Ok(Self {
            child,
            input,
            output,
        })
    }

    async fn stop(&mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }

    async fn reload(&mut self, fields: &Value) -> Result<()> {
        write_request(&mut self.input, 0, Op::Load, fields, &[]).await?;
        let (id, response) = timeout(DEADLINE, read_response(&mut self.output)).await??;
        ensure!(id == 0, "Local voice returned a mismatched response.");
        match response {
            Response::Ready => Ok(()),
            Response::Error(message) => bail!(message),
            _ => bail!("Unexpected voice reload response."),
        }
    }
}

fn disconnected(error: &anyhow::Error) -> bool {
    use std::io::{Error, ErrorKind};
    error.is::<tokio::time::error::Elapsed>()
        || error.downcast_ref::<Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            )
        })
}

impl Worker {
    pub(super) async fn launch(
        config: &WorkerConfig,
        cancel: &CancellationToken,
        compute: &watch::Sender<ComputeStatus>,
    ) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(SPEECH_ARG);
        Self::launch_process(
            cmd,
            config.models(),
            json!({"config": config}),
            cancel,
            !compute::forced(),
            compute,
            match config {
                WorkerConfig::Rvc { custom, .. } => custom.clone(),
                WorkerConfig::Supertonic { .. } => None,
            },
        )
        .await
    }

    pub(super) async fn launch_dictation(
        models: &Path,
        cancel: &CancellationToken,
        compute: &watch::Sender<ComputeStatus>,
    ) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(super::dictation::WORKER_ARG);
        Self::launch_process(
            cmd,
            models,
            json!({}),
            cancel,
            !compute::forced(),
            compute,
            None,
        )
        .await
    }

    async fn launch_process(
        mut cmd: Command,
        runtime: &Path,
        fields: Value,
        cancel: &CancellationToken,
        mut auto: bool,
        compute: &watch::Sender<ComputeStatus>,
        custom: Option<(CustomVoice, RvcTuning)>,
    ) -> Result<Self> {
        ensure!(!cancel.is_cancelled(), "Voice operation cancelled.");
        cmd.current_dir(runtime)
            .env_remove("GGML_BACKEND_PATH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if compute::diagnostics() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut process = Process::spawn(&mut cmd)?;
        let pid = Arc::new(AtomicU32::new(process.child.id().context("No worker PID")?));
        let active_pid = pid.clone();
        let load_fields = fields.clone();
        let (tx, mut rx) = mpsc::channel::<Request>(4);
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let exited = CancellationToken::new();
        let signal_exit = exited.clone();
        tokio::spawn(async move {
            let mut id = 0u64;
            loop {
                let request = tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    request = rx.recv() => match request { Some(r) => r, None => break },
                };
                if request.cancel.is_cancelled() || request.responses.is_closed() {
                    continue;
                }
                id = id.wrapping_add(1);
                let handle = async {
                    let mut delivered = false;
                    let result = exchange(
                        id,
                        &request,
                        &mut process.input,
                        &mut process.output,
                        &mut delivered,
                    )
                    .await;
                    let Err(error) = &result else { return result };
                    if !disconnected(error) {
                        return result;
                    }
                    if compute::diagnostics() {
                        let stage = if load_fields.get("config").is_some() {
                            "speech"
                        } else {
                            "dictation"
                        };
                        let reason = if error.is::<tokio::time::error::Elapsed>() {
                            "deadline"
                        } else {
                            "worker_lost"
                        };
                        let provider = if auto { "auto" } else { "cpu" };
                        eprintln!("stage={stage} provider={provider} reason={reason}");
                    }
                    if !auto
                        || delivered
                        || request.cancel.is_cancelled()
                        || request.responses.is_closed()
                    {
                        return result;
                    }
                    auto = false;
                    process.stop().await;
                    ensure!(
                        !stopped.is_cancelled()
                            && !request.cancel.is_cancelled()
                            && !request.responses.is_closed(),
                        "Voice operation cancelled."
                    );
                    process = Process::spawn(cmd.env("KOHAMI_VOICE_CPU", "1"))?;
                    active_pid.store(
                        process.child.id().context("No worker PID")?,
                        Ordering::Relaxed,
                    );
                    if !matches!(request.op, Op::Load) {
                        process.reload(&load_fields).await?;
                    }
                    ensure!(
                        !request.cancel.is_cancelled() && !request.responses.is_closed(),
                        "Voice operation cancelled."
                    );
                    exchange(
                        id,
                        &request,
                        &mut process.input,
                        &mut process.output,
                        &mut delivered,
                    )
                    .await
                };
                let status = tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    // Drain even a muted turn. The call retains this worker for
                    // the next turn, so its stream must stay on a frame boundary.
                    status = handle => status,
                };
                let failed = status.is_err();
                let response = status.and_then(|r| match r {
                    Response::Error(message) => Err(anyhow!(message)),
                    response => Ok(response),
                });
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    _ = request.cancel.cancelled() => (),
                    _ = request.responses.send(response) => (),
                }
                if failed {
                    break;
                }
            }
            drop(rx);
            process.stop().await;
            signal_exit.cancel();
        });
        let worker = Self(Arc::new(WorkerHandle {
            pid,
            tx,
            stop,
            exited,
            compute: compute.clone(),
            custom,
        }));
        let load = async {
            let mut responses = worker.request(Op::Load, fields, Vec::new(), cancel).await?;
            worker.next(&mut responses, cancel).await
        };
        if let Err(error) = load.await {
            worker.shutdown().await;
            return Err(error);
        }
        Ok(worker)
    }

    pub(super) async fn shutdown(&self) {
        self.0.stop.cancel();
        self.0.exited.cancelled().await;
    }

    pub(crate) fn running(&self) -> bool {
        !self.0.tx.is_closed()
    }

    async fn request(
        &self,
        op: Op,
        fields: Value,
        pcm: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<mpsc::Receiver<Result<Response>>> {
        let (responses, rx) = mpsc::channel(4);
        let request = Request {
            op,
            fields,
            pcm,
            cancel: cancel.clone(),
            responses,
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice operation cancelled."),
            sent = self.0.tx.send(request) => sent.map_err(|_| worker_stopped())?,
        }
        Ok(rx)
    }

    async fn next(
        &self,
        rx: &mut mpsc::Receiver<Result<Response>>,
        cancel: &CancellationToken,
    ) -> Result<Response> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Voice operation cancelled."),
            response = rx.recv() => response.ok_or_else(worker_stopped)?,
        }
    }

    pub async fn transcribe(
        &self,
        samples: Vec<i16>,
        cancel: &CancellationToken,
    ) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        ensure!(
            samples.len() <= MAX_SAMPLES,
            "Voice input is limited to 60 seconds."
        );
        let pcm = samples.into_iter().flat_map(i16::to_le_bytes).collect();
        let mut rx = self
            .request(Op::Transcribe, json!({"sample_rate": RATE}), pcm, cancel)
            .await?;
        let Response::Transcript(text, report) = self.next(&mut rx, cancel).await? else {
            bail!("Voice worker omitted its transcript");
        };
        if let Some(report) = report {
            self.record(report, cancel);
        }
        Ok(text)
    }

    fn record(&self, report: ComputeReport, cancel: &CancellationToken) {
        self.0.compute.send_if_modified(|status| {
            !cancel.is_cancelled()
                && !self.0.stop.is_cancelled()
                && status.record(report, self.0.custom.as_ref())
        });
    }

    pub(super) fn pid(&self) -> u32 {
        self.0.pid.load(Ordering::Relaxed)
    }

    pub(super) async fn measure_speech(
        &self,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<MeasuredSpeech> {
        let fields = json!({"text":text, "measure":true});
        let mut rx = self.request(Op::Speak, fields, Vec::new(), cancel).await?;
        let Response::Audio { rate, pcm } = self.next(&mut rx, cancel).await? else {
            bail!("Missing benchmark audio");
        };
        let Response::Done(ComputeReport::Speech { output, rvc }, rvc_us) =
            self.next(&mut rx, cancel).await?
        else {
            bail!("Missing benchmark results");
        };
        ensure!(
            rvc.is_some() == self.0.custom.is_some() && rvc.is_some() == rvc_us.is_some(),
            "Unexpected benchmark stage"
        );
        Ok(MeasuredSpeech {
            rate,
            pcm,
            output,
            rvc,
            rvc_us,
        })
    }

    pub async fn speak(
        &self,
        text: String,
        cancel: &CancellationToken,
        playback: &mut Playback,
    ) -> Result<()> {
        if text.trim().is_empty() {
            return Ok(());
        }
        ensure!(
            text.len() <= MAX_HEADER / 8,
            "The selected text is too long for a single speech segment."
        );
        let mut rx = self
            .request(Op::Speak, json!({"text": text}), Vec::new(), cancel)
            .await?;
        loop {
            match self.next(&mut rx, cancel).await {
                Ok(Response::Audio { rate, pcm }) => playback.push(&pcm, rate, cancel).await?,
                Ok(Response::Done(report @ ComputeReport::Speech { rvc, .. }, None)) => {
                    ensure!(
                        rvc.is_some() == self.0.custom.is_some(),
                        "Unexpected custom voice report."
                    );
                    self.record(report, cancel);
                    return Ok(());
                }
                Ok(_) => bail!("Voice worker returned an unexpected speech response."),
                Err(error) => {
                    if !cancel.is_cancelled() {
                        self.shutdown().await;
                    }
                    return Err(error);
                }
            }
        }
    }
}

fn worker_stopped() -> anyhow::Error {
    anyhow!("Local voice stopped responding. Retry to start a fresh worker.")
}

async fn write_request(
    input: &mut (impl AsyncWrite + Unpin),
    id: u64,
    op: Op,
    fields: &Value,
    pcm: &[u8],
) -> Result<()> {
    let header = serde_json::to_vec(&RequestHeader {
        id,
        op,
        bytes: pcm.len(),
        fields,
    })?;
    ensure!(
        header.len() <= MAX_HEADER && pcm.len() <= MAX_AUDIO,
        "Voice request exceeded the framing limit."
    );
    timeout(DEADLINE, async {
        input.write_u32_le(header.len() as u32).await?;
        input.write_all(&header).await?;
        input.write_all(pcm).await?;
        input.flush().await
    })
    .await
    .context("Local voice stopped responding.")?
    .context("Could not send to the local voice worker. Retry voice.")
}

async fn exchange(
    id: u64,
    request: &Request,
    input: &mut (impl AsyncWrite + Unpin),
    output: &mut (impl AsyncRead + Unpin),
    delivered: &mut bool,
) -> Result<Response> {
    write_request(input, id, request.op, &request.fields, &request.pcm).await?;
    loop {
        let (response_id, response) = timeout(DEADLINE, read_response(output))
            .await
            .context("Local voice stopped responding.")?
            .context("Could not read the local voice worker response. Retry voice.")?;
        ensure!(
            response_id == id,
            "Local voice returned a mismatched response. Retry voice."
        );
        match (request.op, &response) {
            (_, Response::Error(_)) | (Op::Load, Response::Ready) => return Ok(response),
            (Op::Transcribe, Response::Transcript(text, report))
                if (request.pcm.len() > 512 && report.is_some())
                    || (request.pcm.len() <= 512 && report.is_none() && text.is_empty()) =>
            {
                return Ok(response);
            }
            (Op::Speak, Response::Done(..)) if *delivered => return Ok(response),
            (Op::Speak, Response::Audio { .. }) => {
                tokio::select! {
                    biased;
                    _ = request.cancel.cancelled() => (),
                    _ = request.responses.send(Ok(response)) => (),
                }
                *delivered = true;
            }
            _ => bail!("Local voice returned an unexpected response. Retry voice."),
        }
    }
}

async fn read_response(output: &mut (impl AsyncRead + Unpin)) -> Result<(u64, Response)> {
    let length = output.read_u32_le().await? as usize;
    ensure!(
        (1..=MAX_HEADER).contains(&length),
        "Invalid voice header length"
    );
    let mut buffer = vec![0; length];
    output.read_exact(&mut buffer).await?;
    let ResponseHeader {
        id,
        op,
        bytes,
        text,
        sample_rate,
        message,
        compute,
        rvc_us,
    } = serde_json::from_slice(&buffer)?;
    ensure!(
        rvc_us.is_none()
            || matches!(
                (&op, compute),
                (
                    ResponseOp::Done,
                    Some(ComputeReport::Speech { rvc: Some(_), .. })
                )
            ),
        "Unexpected voice conversion timing"
    );
    ensure!(
        bytes <= MAX_AUDIO && bytes.is_multiple_of(2),
        "Invalid voice PCM length"
    );
    let speech_device = |device| !matches!(device, Compute::Vulkan | Compute::Metal);
    let response = match (op, bytes, text, sample_rate, message, compute) {
        (ResponseOp::Audio, 1.., None, Some(rate @ 8_000..=192_000), None, None) => {
            let mut pcm = vec![0; bytes];
            output.read_exact(&mut pcm).await?;
            Response::Audio { rate, pcm }
        }
        (
            ResponseOp::Transcript,
            0,
            Some(text),
            None,
            None,
            report @ (None
            | Some(ComputeReport::Dictation {
                input: Compute::Cpu | Compute::CpuFallback | Compute::Vulkan | Compute::Metal,
            })),
        ) => Response::Transcript(text, report),
        (ResponseOp::Error, 0, None, None, Some(message), None) if message.len() <= 512 => {
            Response::Error(message)
        }
        (ResponseOp::Ready, 0, None, None, None, None) => Response::Ready,
        (
            ResponseOp::Done,
            0,
            None,
            None,
            None,
            Some(report @ ComputeReport::Speech { output, rvc }),
        ) if speech_device(output) && rvc.is_none_or(speech_device) => {
            Response::Done(report, rvc_us)
        }
        _ => bail!("Invalid local voice response fields"),
    };
    Ok((id, response))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(header: Value) -> Vec<u8> {
        let data = serde_json::to_vec(&header).unwrap();
        [(data.len() as u32).to_le_bytes().as_slice(), &data].concat()
    }

    #[tokio::test]
    async fn cancelled_turn_drains_to_the_next_response_without_audio() -> Result<()> {
        let (responses, mut rx) = mpsc::channel(4);
        let request = Request {
            op: Op::Speak,
            fields: json!({"text":"cancelled"}),
            pcm: vec![],
            cancel: CancellationToken::new(),
            responses,
        };
        let mut bytes = frame(json!({"id":1,"op":"audio","bytes":2,"sample_rate":24000}));
        bytes.extend([1, 0]);
        bytes.extend(frame(
            json!({"id":1,"op":"done","bytes":0,"compute":{"stage":"speech","output":"cpu"}}),
        ));
        bytes.extend(frame(json!({"id":2,"op":"ready","bytes":0})));
        let mut input = bytes.as_slice();
        request.cancel.cancel();
        exchange(1, &request, &mut tokio::io::sink(), &mut input, &mut false).await?;
        assert!(rx.try_recv().is_err());
        assert!(matches!(
            read_response(&mut input).await?,
            (2, Response::Ready)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn only_disconnect_before_delivery_is_replayable() {
        let (responses, mut rx) = mpsc::channel(4);
        let request = Request {
            op: Op::Speak,
            fields: json!({"text":"hello"}),
            pcm: vec![],
            cancel: CancellationToken::new(),
            responses,
        };
        let mut audio = frame(json!({"id":1,"op":"audio","bytes":2,"sample_rate":24000}));
        audio.extend([1, 0]);
        for (bytes, lost, sent) in [
            (vec![], true, false),
            (audio, true, true),
            (frame(json!({"id":2,"op":"ready","bytes":0})), false, false),
            (frame(json!({"id":1,"op":"done","bytes":0})), false, false),
            (vec![0; 4], false, false),
        ] {
            let mut delivered = false;
            let error = exchange(
                1,
                &request,
                &mut tokio::io::sink(),
                &mut bytes.as_slice(),
                &mut delivered,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(disconnected(&error), lost);
            assert_eq!(delivered, sent);
            assert_eq!(rx.try_recv().is_ok(), sent);
        }
        let bytes = frame(json!({"id":1,"op":"error","bytes":0,"message":"model"}));
        assert!(matches!(
            exchange(
                1,
                &request,
                &mut tokio::io::sink(),
                &mut bytes.as_slice(),
                &mut false
            )
            .await,
            Ok(Response::Error(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crashed_worker_reloads_once_and_replays_original_pcm() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        for (file, id) in [("ready", 1), ("reload", 0)] {
            std::fs::write(
                path.join(file),
                frame(json!({"op":"ready","id":id,"bytes":0})),
            )?;
        }
        for id in [2, 3] {
            std::fs::write(
                path.join(format!("reply{id}")),
                frame(
                    json!({"op":"transcript","id":id,"text":"ok","bytes":0,"compute":{"stage":"dictation","input":"cpu_fallback"}}),
                ),
            )?;
        }
        let mut cmd = Command::new("sh");
        cmd.env_remove("KOHAMI_VOICE_CPU").arg("-ec").arg(
            r#"
            read_frame() {
                n=$(dd bs=1 count=4 2>/dev/null | od -An -tu4 | tr -d ' ')
                dd bs=1 count=$n 2>/dev/null >header
            }
            read_frame
            if [ "${KOHAMI_VOICE_CPU:-}" != 1 ]; then
                cat ready
                read_frame
                dd bs=1 count=600 2>/dev/null >original
                exit 1
            fi
            cat reload
            read_frame
            dd bs=1 count=600 2>/dev/null | cmp - original
            cat reply2
            read_frame
            dd bs=1 count=600 2>/dev/null >/dev/null
            cat reply3
        "#,
        );
        let cancel = CancellationToken::new();
        let (compute, mut status) = watch::channel(ComputeStatus::default());
        let worker =
            Worker::launch_process(cmd, path, json!({}), &cancel, true, &compute, None).await?;
        assert!(!status.has_changed()?);
        for i in 0..2 {
            assert_eq!(worker.transcribe(vec![17; 300], &cancel).await?, "ok");
            assert_eq!(status.has_changed()?, i == 0);
            assert_eq!(status.borrow_and_update().input, Some(Compute::CpuFallback));
        }
        cancel.cancel();
        worker.record(
            ComputeReport::Dictation {
                input: Compute::Vulkan,
            },
            &cancel,
        );
        assert!(!status.has_changed()?);
        assert_eq!(std::fs::read(path.join("original"))?, [17, 0].repeat(300));
        worker.shutdown().await;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crash_after_audio_never_replays_the_segment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        std::fs::write(
            path.join("ready"),
            frame(json!({"op":"ready","id":1,"bytes":0})),
        )?;
        let mut audio = frame(json!({"op":"audio","id":2,"bytes":2,"sample_rate":24000}));
        audio.extend([42, 0]);
        std::fs::write(path.join("audio"), audio)?;
        let mut cmd = Command::new("sh");
        cmd.env_remove("KOHAMI_VOICE_CPU").arg("-ec").arg(
            r#"
            if [ "${KOHAMI_VOICE_CPU:-}" = 1 ]; then touch replayed; exit 1; fi
            for response in ready audio; do
                n=$(dd bs=1 count=4 2>/dev/null | od -An -tu4 | tr -d ' ')
                dd bs=1 count=$n 2>/dev/null >/dev/null
                cat "$response"
            done
            exit 1
            "#,
        );
        let cancel = CancellationToken::new();
        let (compute, status) = watch::channel(ComputeStatus::default());
        let worker =
            Worker::launch_process(cmd, path, json!({}), &cancel, true, &compute, None).await?;
        let mut rx = worker
            .request(Op::Speak, json!({"text":"test"}), vec![], &cancel)
            .await?;
        assert!(matches!(rx.recv().await, Some(Ok(Response::Audio { pcm, .. })) if pcm == [42, 0]));
        assert!(matches!(rx.recv().await, Some(Err(_))));
        worker.shutdown().await;
        assert!(!path.join("replayed").exists());
        assert!(!status.has_changed()?);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_misplaced_or_invalid_compute() {
        let input = json!({"stage":"dictation","input":"vulkan"});
        for header in [
            json!({"id":1,"op":"ready","bytes":0,"compute":input}),
            json!({"id":1,"op":"audio","bytes":2,"sample_rate":16000,"compute":input}),
            json!({"id":1,"op":"error","bytes":0,"message":"error","compute":input}),
            json!({"id":1,"op":"done","bytes":0,"compute":input}),
            json!({"id":1,"op":"done","bytes":0}),
            json!({"id":1,"op":"transcript","bytes":0,"text":"ok","compute":{"stage":"speech","output":"cpu"}}),
            json!({"id":1,"op":"transcript","bytes":0,"text":"ok","compute":{"stage":"dictation","input":"direct_ml"}}),
            json!({"id":1,"op":"done","bytes":0,"compute":{"stage":"speech","output":"metal"}}),
            json!({"id":1,"op":"done","bytes":0,"compute":{"stage":"speech","output":"cpu","path":"x"}}),
            json!({"id":1,"op":"ready","bytes":0,"compute":null}),
            json!({"id":1,"op":"ready","bytes":0,"rvc_us":100}),
            json!({"id":1,"op":"done","bytes":0,"compute":{"stage":"speech","output":"cpu"},"rvc_us":100}),
        ] {
            let data = frame(header);
            let err = read_response(&mut data.as_slice()).await.err().unwrap();
            assert!(!disconnected(&err));
        }
    }

    #[tokio::test]
    async fn rejects_audio_without_rate_before_reading_payload() {
        let header = br#"{"id":1,"op":"audio","bytes":2}"#;
        let frame = [(header.len() as u32).to_le_bytes().as_slice(), header].concat();
        let error = read_response(&mut frame.as_slice()).await.err().unwrap();
        assert!(error.to_string().contains("response fields"));
    }

    #[tokio::test]
    async fn parses_two_frames_without_eating_next_header() {
        let mut data = Vec::new();
        for (header, audio) in [
            (
                br#"{"id":9,"op":"audio","bytes":2,"sample_rate":22050}"#.as_slice(),
                b"\x11\x80".as_slice(),
            ),
            (
                br#"{"id":9,"op":"done","bytes":0,"compute":{"stage":"speech","output":"web_gpu_cpu"}}"#.as_slice(),
                b"".as_slice(),
            ),
        ] {
            data.extend_from_slice(&(header.len() as u32).to_le_bytes());
            data.extend_from_slice(header);
            data.extend_from_slice(audio);
        }
        let mut input = data.as_slice();
        assert!(matches!(
            read_response(&mut input).await.unwrap(),
            (9, Response::Audio { rate: 22050, pcm }) if pcm.as_slice() == b"\x11\x80"
        ));
        assert!(matches!(
            read_response(&mut input).await.unwrap(),
            (
                9,
                Response::Done(
                    ComputeReport::Speech {
                        output: Compute::WebGpuCpu,
                        rvc: None
                    },
                    None
                )
            )
        ));
        assert!(input.is_empty());
    }
}
