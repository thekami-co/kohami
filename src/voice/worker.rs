use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::Command,
    sync::mpsc,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{
    RvcTuning,
    audio::{MAX_SAMPLES, Playback, RATE},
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

pub(super) fn session_builder() -> ort::Result<ort::session::builder::SessionBuilder> {
    // Only one model runs at once. Do not let idle pools contend with local chat.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
    Ok(ort::session::Session::builder()?
        .with_intra_threads(threads)?
        .with_intra_op_spinning(false)?)
}

pub(super) fn session(path: &Path) -> Result<ort::session::Session> {
    session_builder()?.commit_from_file(path).with_context(|| {
        format!(
            "Could not load {}. Repair voice in Settings.",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })
}

struct Speech {
    base: super::supertonic::Supertonic,
    conversion: Option<super::rvc::Conversion>,
}

impl Speech {
    fn load(config: WorkerConfig) -> Result<Self> {
        let base = super::supertonic::Supertonic::load(config.models())?;
        let conversion = match config {
            WorkerConfig::Supertonic { .. } => None,
            WorkerConfig::Rvc { assets, custom, .. } => {
                super::rvc::Conversion::load(&assets, custom)?
            }
        };
        Ok(Self { base, conversion })
    }

    fn speak(&mut self, text: &str) -> Result<(u32, Vec<f32>)> {
        ensure!(text.len() <= MAX_HEADER / 8, "Speech segment is too long.");
        let (rate, samples) = self.base.speak(text)?;
        match &mut self.conversion {
            Some(rvc) => rvc.convert(samples, rate),
            None => Ok((rate, samples)),
        }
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
            SpeechRequest::Speak { id, bytes: 0, text } => {
                let worker = speech.as_mut().context("Voice not loaded")?;
                (id, worker.speak(&text).map(Some))
            }
            _ => bail!("Invalid speech request"),
        };
        let header = match result {
            Ok(None) => json!({"id": id, "op": "ready", "bytes": 0}),
            Ok(Some((rate, samples))) => {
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
                json!({"id": id, "op": "done", "bytes": 0})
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
struct RequestHeader {
    id: u64,
    op: Op,
    bytes: usize,
    #[serde(flatten)]
    fields: Value,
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
}

enum Response {
    Ready,
    Transcript(String),
    Audio { rate: u32, pcm: Vec<u8> },
    Done,
    Error(String),
}

impl Worker {
    pub(crate) async fn launch(config: &WorkerConfig, cancel: &CancellationToken) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(SPEECH_ARG);
        Self::launch_process(cmd, config.models(), json!({"config": config}), cancel).await
    }

    pub(super) async fn launch_dictation(
        models: &Path,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(super::dictation::WORKER_ARG);
        Self::launch_process(cmd, models, json!({}), cancel).await
    }

    async fn launch_process(
        mut cmd: Command,
        runtime: &Path,
        fields: Value,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        ensure!(!cancel.is_cancelled(), "Voice operation cancelled.");
        cmd.current_dir(runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = cmd
            .spawn()
            .context("Could not start the private voice runtime. Repair voice and retry.")?;
        let mut input = child
            .stdin
            .take()
            .context("Voice worker stdin is unavailable")?;
        let mut output = child
            .stdout
            .take()
            .context("Voice worker stdout is unavailable")?;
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
                let responses = request.responses.clone();
                let status = tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    status = exchange(id, request, &mut input, &mut output) => status,
                };
                if let Err(error) = status {
                    let _ = responses.try_send(Err(error));
                    break;
                }
            }
            drop(rx);
            drop(input);
            let _ = child.start_kill();
            let _ = child.wait().await;
            signal_exit.cancel();
        });
        let worker = Self(Arc::new(WorkerHandle { tx, stop, exited }));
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
        let Response::Transcript(text) = self.next(&mut rx, cancel).await? else {
            bail!("Voice worker omitted its transcript");
        };
        Ok(text)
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
                Ok(Response::Done) => return Ok(()),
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

async fn exchange(
    id: u64,
    request: Request,
    input: &mut (impl AsyncWrite + Unpin),
    output: &mut (impl AsyncRead + Unpin),
) -> Result<()> {
    let Request {
        op,
        fields,
        pcm,
        cancel,
        responses,
    } = request;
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
        input.write_all(&pcm).await?;
        input.flush().await
    })
    .await
    .map_err(|_| worker_stopped())?
    .context("Could not send to the local voice worker. Retry voice.")?;
    drop(pcm);
    loop {
        let (response_id, response) = timeout(DEADLINE, read_response(output))
            .await
            .map_err(|_| worker_stopped())?
            .context("Could not read the local voice worker response. Retry voice.")?;
        ensure!(
            response_id == id,
            "Local voice returned a mismatched response. Retry voice."
        );
        let ended = match (op, &response) {
            (_, Response::Error(_))
            | (Op::Load, Response::Ready)
            | (Op::Transcribe, Response::Transcript(_))
            | (Op::Speak, Response::Done) => true,
            (Op::Speak, Response::Audio { .. }) => false,
            _ => bail!("Local voice returned an unexpected response. Retry voice."),
        };
        if !cancel.is_cancelled() && !responses.is_closed() {
            let result = match response {
                Response::Error(message) => Err(anyhow!(message)),
                response => Ok(response),
            };
            tokio::select! {
                _ = cancel.cancelled() => (),
                _ = responses.send(result) => (),
            }
        }
        if ended {
            return Ok(());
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
    } = serde_json::from_slice(&buffer)?;
    ensure!(
        bytes <= MAX_AUDIO && bytes.is_multiple_of(2),
        "Invalid voice PCM length"
    );
    let response = match (op, bytes, text, sample_rate, message) {
        (ResponseOp::Audio, 1.., None, Some(rate @ 8_000..=192_000), None) => {
            let mut pcm = vec![0; bytes];
            output.read_exact(&mut pcm).await?;
            Response::Audio { rate, pcm }
        }
        (ResponseOp::Transcript, 0, Some(text), None, None) => Response::Transcript(text),
        (ResponseOp::Error, 0, None, None, Some(message)) if message.len() <= 512 => {
            Response::Error(message)
        }
        (ResponseOp::Ready, 0, None, None, None) => Response::Ready,
        (ResponseOp::Done, 0, None, None, None) => Response::Done,
        _ => bail!("Invalid local voice response fields"),
    };
    Ok((id, response))
}

#[cfg(test)]
mod tests {
    use super::*;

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
                br#"{"id":9,"op":"done","bytes":0}"#.as_slice(),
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
            (9, Response::Done)
        ));
        assert!(input.is_empty());
    }
}
