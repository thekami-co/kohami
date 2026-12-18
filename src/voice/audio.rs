use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc as thread_channel,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use ringbuf::{
    HeapCons, HeapProd, HeapRb,
    traits::{Consumer, Producer, Split},
};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::sleep,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::worker::Worker;

pub const RATE: u32 = 16_000;
pub(super) const FRAME: usize = RATE as usize / 50;
pub(super) const MAX_SAMPLES: usize = 60 * RATE as usize;
const BLOCK: usize = 256;
const POLL: Duration = Duration::from_millis(8);
const DEVICE_STALL: Duration = Duration::from_secs(3);

/// The stream lives on its own thread: some CPAL backends have !Send streams.
/// Dropping the sender immediately releases that thread and closes the device.
struct DeviceLifetime {
    active: Arc<AtomicBool>,
    stop: Option<thread_channel::Sender<()>>,
}

impl DeviceLifetime {
    fn stop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.stop.take();
    }
}

impl Drop for DeviceLifetime {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn open_device<T: Send + 'static>(
    name: &'static str,
    setup: impl FnOnce(Arc<AtomicBool>) -> Result<(cpal::Stream, T)> + Send + 'static,
) -> Result<(DeviceLifetime, T)> {
    let (stop, done) = thread_channel::channel();
    let (ready, result) = oneshot::channel();
    let active = Arc::new(AtomicBool::new(true));
    let active_on_thread = active.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            if !active_on_thread.load(Ordering::Acquire) {
                return;
            }
            match setup(active_on_thread) {
                Ok((stream, resource)) => {
                    if ready.send(Ok(resource)).is_ok() {
                        let _ = done.recv();
                    }
                    drop(stream);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        })
        .context("Could not start the audio device thread")?;
    let lifetime = DeviceLifetime {
        active,
        stop: Some(stop),
    };
    Ok((
        lifetime,
        result
            .await
            .context("Audio device did not open. Reconnect it and retry.")??,
    ))
}

struct Converter {
    engine: SincFixedIn<f32>,
    input: [Vec<f32>; 1],
    output: [Vec<f32>; 1],
    ratio: f64,
    delay: usize,
    read: usize,
    written: usize,
}

impl Converter {
    fn new(from: u32, to: u32) -> Result<Option<Self>> {
        ensure!(
            from != 0 && to != 0,
            "The audio device reported an invalid sample rate."
        );
        if from == to {
            return Ok(None);
        }
        let ratio = f64::from(to) / f64::from(from);
        let engine = SincFixedIn::new(
            ratio,
            1.0,
            SincInterpolationParameters {
                sinc_len: 128,
                f_cutoff: 0.93,
                oversampling_factor: 128,
                interpolation: SincInterpolationType::Linear,
                window: WindowFunction::BlackmanHarris2,
            },
            BLOCK,
            1,
        )?;
        let delay = engine.output_delay();
        let output = [vec![0.0; engine.output_frames_max()]];
        Ok(Some(Self {
            engine,
            input: [Vec::with_capacity(BLOCK)],
            output,
            ratio,
            delay,
            read: 0,
            written: 0,
        }))
    }

    fn append(&mut self, mut input: &[f32], mut write: impl FnMut(&[f32])) -> Result<()> {
        self.read += input.len();
        while !input.is_empty() {
            let take = (BLOCK - self.input[0].len()).min(input.len());
            self.input[0].extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.input[0].len() == BLOCK {
                self.process(&mut write, usize::MAX)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self, mut write: impl FnMut(&[f32])) -> Result<()> {
        let until = (self.read as f64 * self.ratio).round() as usize;
        while self.written < until {
            self.input[0].resize(BLOCK, 0.0);
            self.process(&mut write, until)?;
        }
        Ok(())
    }

    fn process(&mut self, write: &mut impl FnMut(&[f32]), until: usize) -> Result<()> {
        let (_, samples) = self
            .engine
            .process_into_buffer(&self.input, &mut self.output, None)?;
        self.input[0].clear();
        let discard = self.delay.min(samples);
        self.delay -= discard;
        let count = (samples - discard).min(until - self.written);
        write(&self.output[0][discard..discard + count]);
        self.written += count;
        Ok(())
    }
}

pub(super) fn resample_input(samples: Vec<f32>, rate: u32) -> Result<Vec<f32>> {
    let Some(mut converter) = Converter::new(rate, RATE)? else {
        return Ok(samples);
    };
    let mut result = Vec::with_capacity((samples.len() * RATE as usize).div_ceil(rate as usize));
    converter.append(&samples, |s| result.extend_from_slice(s))?;
    converter.finish(|s| result.extend_from_slice(s))?;
    Ok(result)
}

pub(super) fn pcm(value: f32) -> i16 {
    (value.clamp(-1.0, 1.0) * 32768.0).round() as i16
}

pub(super) fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples
        .iter()
        .map(|s| (f32::from(*s) / 32768.0).powi(2))
        .sum::<f32>()
        / samples.len() as f32)
        .sqrt()
}

struct Input {
    rate: u32,
    ring: HeapCons<f32>,
    status: Arc<AtomicU32>,
    producer_closed: oneshot::Receiver<()>,
}

struct InputProducer {
    ring: HeapProd<f32>,
    _alive: oneshot::Sender<()>,
}

impl InputProducer {
    fn push(&mut self, sample: f32) -> bool {
        self.ring.try_push(sample).is_ok()
    }
}

pub struct Capture {
    device: DeviceLifetime,
    input: Input,
    converter: Option<Converter>,
    buffer: Vec<f32>,
    last_input: Instant,
}

const DEVICE_FAILED: u32 = 1;
const INPUT_OVERFLOW: u32 = 2;

macro_rules! sample_format {
    ($format:expr, $build:ident, $($arg:expr),+ $(,)?) => { match $format {
        SampleFormat::I8 => $build::<i8>($($arg),+),
        SampleFormat::I16 => $build::<i16>($($arg),+),
        SampleFormat::I32 => $build::<i32>($($arg),+),
        SampleFormat::I64 => $build::<i64>($($arg),+),
        SampleFormat::U8 => $build::<u8>($($arg),+),
        SampleFormat::U16 => $build::<u16>($($arg),+),
        SampleFormat::U32 => $build::<u32>($($arg),+),
        SampleFormat::U64 => $build::<u64>($($arg),+),
        SampleFormat::F32 => $build::<f32>($($arg),+),
        SampleFormat::F64 => $build::<f64>($($arg),+),
        _ => bail!("The default audio device uses an unsupported sample format."),
    } };
}

fn input_stream<T: SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: InputProducer,
    status: Arc<AtomicU32>,
    active: Arc<AtomicBool>,
) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let failed = status.clone();
    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                if !active.load(Ordering::Relaxed) || status.load(Ordering::Relaxed) != 0 {
                    return;
                }
                for frame in data.chunks_exact(channels) {
                    let sample =
                        frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32;
                    if !producer.push(sample) {
                        status.store(INPUT_OVERFLOW, Ordering::Release);
                        return;
                    }
                }
            },
            move |_| {
                failed.store(DEVICE_FAILED, Ordering::Release);
            },
            None,
        )
        .context("Could not access the microphone. Check microphone permissions and try again.")?;
    Ok(stream)
}

impl Capture {
    pub async fn start() -> Result<Self> {
        let (device, input) = open_device("kohami-microphone", |active| {
            let device = cpal::default_host()
                .default_input_device()
                .context("No default microphone. Connect one and retry.")?;
            let supported = device
                .default_input_config()
                .context("Could not configure the microphone. Check permissions and retry.")?;
            let rate = supported.sample_rate().0;
            let config = supported.config();
            ensure!(
                config.channels > 0 && rate > 0,
                "The microphone reported an invalid stream format."
            );
            ensure!(
                active.load(Ordering::Acquire),
                "Microphone startup cancelled."
            );
            let (writer, ring) = HeapRb::new(rate as usize).split();
            let (alive, producer_closed) = oneshot::channel();
            let producer = InputProducer {
                ring: writer,
                _alive: alive,
            };
            let status = Arc::new(AtomicU32::new(0));
            let stream = sample_format!(
                supported.sample_format(),
                input_stream,
                &device,
                &config,
                producer,
                status.clone(),
                active.clone()
            )?;
            ensure!(
                active.load(Ordering::Acquire),
                "Microphone startup cancelled."
            );
            stream
                .play()
                .context("Could not start the microphone. Check permissions and retry.")?;
            Ok((
                stream,
                Input {
                    rate,
                    ring,
                    status,
                    producer_closed,
                },
            ))
        })
        .await?;
        let converter = Converter::new(input.rate, RATE)?;
        Ok(Self {
            device,
            input,
            converter,
            buffer: vec![0.0; BLOCK * 8],
            last_input: Instant::now(),
        })
    }

    fn error_status(&self) -> Result<()> {
        match self.input.status.load(Ordering::Acquire) {
            DEVICE_FAILED => bail!(
                "The microphone was disconnected or stopped responding. Reconnect it and retry."
            ),
            INPUT_OVERFLOW => bail!("The microphone buffer overflowed. Try recording again."),
            _ => Ok(()),
        }
    }

    fn read_ready(&mut self, output: &mut Vec<i16>) -> Result<usize> {
        self.error_status()?;
        let count = self.input.ring.pop_slice(&mut self.buffer);
        let data = &self.buffer[..count];
        if let Some(converter) = &mut self.converter {
            converter.append(data, |samples| {
                output.extend(samples.iter().copied().map(pcm))
            })?;
        } else {
            output.extend(data.iter().copied().map(pcm));
        }
        Ok(count)
    }

    pub(crate) async fn read_into(&mut self, output: &mut Vec<i16>) -> Result<()> {
        let previous = output.len();
        loop {
            if self.read_ready(output)? != 0 {
                self.last_input = Instant::now();
            } else if self.last_input.elapsed() >= DEVICE_STALL {
                bail!("The microphone stopped delivering audio. Reconnect it and retry.");
            }
            if output.len() != previous {
                return Ok(());
            }
            sleep(POLL).await;
        }
    }

    async fn finish(mut self, output: &mut Vec<i16>) -> Result<()> {
        self.device.stop();
        // An in-flight callback can still enqueue samples until it drops the producer.
        let _ = (&mut self.input.producer_closed).await;
        while self.read_ready(output)? != 0 {}
        if let Some(converter) = &mut self.converter {
            converter.finish(|samples| output.extend(samples.iter().copied().map(pcm)))?;
        }
        Ok(())
    }
}

struct OutputStatus {
    failed: AtomicBool,
    start: Instant,
    last_callback: AtomicU64,
    first_start: AtomicU64,
    last_end: AtomicU64,
    samples: AtomicU64,
    rms: AtomicU32,
}

#[derive(Clone)]
pub(crate) struct OutputMeter(Arc<OutputStatus>);

impl OutputMeter {
    pub(crate) fn played(&self) -> u64 {
        self.0.samples.load(Ordering::Acquire)
    }

    pub(crate) fn check(&self) -> Result<()> {
        let since_callback = self
            .0
            .start
            .elapsed()
            .as_nanos()
            .saturating_sub(u128::from(self.0.last_callback.load(Ordering::Relaxed)));
        ensure!(
            !self.0.failed.load(Ordering::Acquire) && since_callback < DEVICE_STALL.as_nanos(),
            "The speakers were disconnected or stopped responding. Reconnect them and retry."
        );
        Ok(())
    }

    pub(crate) fn started_after(&self, samples: u64) -> bool {
        self.played() > samples
            && self.0.start.elapsed().as_nanos()
                >= u128::from(self.0.first_start.load(Ordering::Relaxed))
    }

    pub(crate) fn level(&self) -> f32 {
        let now = self.0.start.elapsed().as_nanos();
        if now >= u128::from(self.0.first_start.load(Ordering::Relaxed))
            && now < u128::from(self.0.last_end.load(Ordering::Relaxed))
        {
            f32::from_bits(self.0.rms.load(Ordering::Relaxed))
        } else {
            0.0
        }
    }
}

struct Output {
    rate: u32,
    ring: HeapProd<f32>,
    meter: OutputMeter,
}

pub struct Playback {
    _device: DeviceLifetime,
    output: Output,
    sent: u64,
}

fn output_stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut ring: HeapCons<f32>,
    status: Arc<OutputStatus>,
    active: Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate.0);
    let failed = status.clone();
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], info| {
                let now = status.start.elapsed();
                status
                    .last_callback
                    .store(now.as_nanos() as u64, Ordering::Relaxed);
                let running =
                    active.load(Ordering::Relaxed) && !status.failed.load(Ordering::Relaxed);
                let mut sum = 0.0;
                let mut played = 0u64;
                for frame in data.chunks_exact_mut(channels) {
                    let value = if running {
                        ring.try_pop().map(|sample| sample.clamp(-1.0, 1.0))
                    } else {
                        None
                    };
                    if let Some(value) = value {
                        played += 1;
                        sum += value * value;
                    }
                    frame.fill(T::from_sample(value.unwrap_or_default()));
                }
                if played > 0 {
                    let timestamp = info.timestamp();
                    let delay = timestamp
                        .playback
                        .duration_since(&timestamp.callback)
                        .unwrap_or_default();
                    let start = now + delay;
                    let end = start + Duration::from_secs_f64(played as f64 / rate);
                    if now.as_nanos() >= u128::from(status.last_end.load(Ordering::Relaxed)) {
                        status
                            .first_start
                            .store(start.as_nanos() as u64, Ordering::Relaxed);
                    }
                    status
                        .rms
                        .store((sum / played as f32).sqrt().to_bits(), Ordering::Relaxed);
                    status.last_end.store(
                        end.as_nanos().min(u64::MAX as u128) as u64,
                        Ordering::Release,
                    );
                    status.samples.fetch_add(played, Ordering::Release);
                }
            },
            move |_| {
                failed.failed.store(true, Ordering::Release);
            },
            None,
        )
        .context("Could not access the speakers. Check the selected output device and retry.")?;
    Ok(stream)
}

impl Playback {
    pub async fn start() -> Result<Self> {
        let (_device, output) = open_device("kohami-speakers", |active| {
            let device = cpal::default_host()
                .default_output_device()
                .context("No default speakers. Connect an output device and retry.")?;
            let supported = device.default_output_config().context(
                "Could not configure the speakers. Check the selected device and retry.",
            )?;
            let rate = supported.sample_rate().0;
            let config = supported.config();
            ensure!(
                config.channels > 0 && rate > 0,
                "The speakers reported an invalid stream format."
            );
            let (ring, reader) = HeapRb::new(rate as usize / 2).split();
            let meter = OutputMeter(Arc::new(OutputStatus {
                failed: AtomicBool::new(false),
                start: Instant::now(),
                last_end: AtomicU64::new(0),
                first_start: AtomicU64::new(0),
                last_callback: AtomicU64::new(0),
                samples: AtomicU64::new(0),
                rms: AtomicU32::new(0),
            }));
            let stream = sample_format!(
                supported.sample_format(),
                output_stream,
                &device,
                &config,
                reader,
                meter.0.clone(),
                active
            )?;
            stream
                .play()
                .context("Could not start the speakers. Check the selected device and retry.")?;
            Ok((stream, Output { rate, ring, meter }))
        })
        .await?;
        Ok(Self {
            _device,
            output,
            sent: 0,
        })
    }

    pub(crate) fn meter(&self) -> OutputMeter {
        self.output.meter.clone()
    }

    pub(crate) fn check(&self, cancel: &CancellationToken) -> Result<()> {
        ensure!(!cancel.is_cancelled(), "Voice playback cancelled.");
        self.output.meter.check()
    }

    pub(crate) async fn push(
        &mut self,
        pcm: &[u8],
        rate: u32,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut converter = Converter::new(rate, self.output.rate)?;
        let mut input = [0.0; BLOCK];
        let mut output = Vec::new();
        for block in pcm.chunks(BLOCK * 2) {
            let frames = block.len() / 2;
            for (dest, sample) in input.iter_mut().zip(block.as_chunks::<2>().0) {
                *dest = f32::from(i16::from_le_bytes(*sample)) / 32768.0;
            }
            if let Some(converter) = &mut converter {
                output.clear();
                converter.append(&input[..frames], |samples| {
                    output.extend_from_slice(samples)
                })?;
                self.enqueue(&output, cancel).await?;
            } else {
                self.enqueue(&input[..frames], cancel).await?;
            }
        }
        if let Some(mut converter) = converter {
            output.clear();
            converter.finish(|samples| output.extend_from_slice(samples))?;
            self.enqueue(&output, cancel).await?;
        }
        Ok(())
    }

    async fn enqueue(&mut self, mut frames: &[f32], cancel: &CancellationToken) -> Result<()> {
        while !frames.is_empty() {
            self.check(cancel)?;
            let added = self.output.ring.push_slice(frames);
            self.sent += added as u64;
            frames = &frames[added..];
            if !frames.is_empty() {
                sleep(POLL).await;
            }
        }
        Ok(())
    }

    pub async fn drain(&mut self, cancel: &CancellationToken) -> Result<()> {
        loop {
            self.check(cancel)?;
            let status = &self.output.meter.0;
            if status.samples.load(Ordering::Acquire) >= self.sent
                && status.start.elapsed().as_nanos()
                    >= u128::from(status.last_end.load(Ordering::Acquire))
            {
                return Ok(());
            }
            sleep(POLL).await;
        }
    }
}

pub struct Dictation {
    _discard: DropGuard,
    stop: CancellationToken,
    levels: watch::Receiver<Option<f32>>,
    task: JoinHandle<Result<Vec<i16>>>,
}

impl Dictation {
    pub async fn start(metered: bool) -> Result<Self> {
        let mut capture = Capture::start().await?;
        let stop = CancellationToken::new();
        let discard = CancellationToken::new();
        let (level, levels) = watch::channel(Some(0.));
        let (finish, abort) = (stop.clone(), discard.clone());
        let task = tokio::spawn(async move {
            let mut samples = Vec::new();
            let mut measured = 0;
            let drain = loop {
                if samples.len() >= MAX_SAMPLES {
                    break false;
                }
                tokio::select! {
                    biased;
                    _ = abort.cancelled() => return Ok(Vec::new()),
                    _ = finish.cancelled() => break true,
                    data = capture.read_into(&mut samples) => data?,
                }
                if metered && samples.len() - measured >= FRAME * 2 {
                    let strength = rms(&samples[measured..]);
                    level.send_if_modified(|prev| {
                        if prev.is_some_and(|old| (strength - old).abs() < 0.001) {
                            return false;
                        }
                        *prev = Some(strength);
                        true
                    });
                    measured = samples.len();
                }
            };
            if drain {
                capture.finish(&mut samples).await?;
            } else {
                drop(capture);
            }
            samples.truncate(MAX_SAMPLES);
            level.send_replace(None);
            Ok(samples)
        });
        Ok(Self {
            _discard: discard.drop_guard(),
            stop,
            levels,
            task,
        })
    }

    /// Normalized microphone RMS while recording; `None` once capture ends.
    pub fn levels(&self) -> watch::Receiver<Option<f32>> {
        self.levels.clone()
    }

    pub async fn completion(&mut self) {
        let _ = self.levels.wait_for(Option::is_none).await;
    }

    pub async fn finish(
        self,
        worker: &Worker,
        cancel: &CancellationToken,
    ) -> Result<Option<String>> {
        self.stop.cancel();
        let samples = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Dictation cancelled."),
            samples = self.task => samples??,
        };
        if !samples.chunks(FRAME).any(|frame| rms(frame) >= 0.003) {
            return Ok(None);
        }
        let text = worker.transcribe(samples, cancel).await?;
        Ok((!text.trim().is_empty()).then_some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn silence_and_voice_do_not_end_dictation_before_the_capture_limit() {
        let (level, levels) = watch::channel(Some(0.));
        let mut recording = Dictation {
            _discard: CancellationToken::new().drop_guard(),
            stop: CancellationToken::new(),
            levels,
            task: tokio::spawn(async { Ok(Vec::new()) }),
        };
        let completion = recording.completion();
        tokio::pin!(completion);
        for strength in [0.25, 0.] {
            level.send_replace(Some(strength));
            assert!(futures::poll!(completion.as_mut()).is_pending());
        }
        level.send_replace(None);
        assert!(futures::poll!(completion.as_mut()).is_ready());
    }

    #[tokio::test]
    async fn stopping_capture_keeps_samples_from_the_last_callback() -> Result<()> {
        let (writer, ring) = HeapRb::new(4).split();
        let (alive, producer_closed) = oneshot::channel();
        let mut producer = InputProducer {
            ring: writer,
            _alive: alive,
        };
        let (stop, stopped) = thread_channel::channel();
        let capture = Capture {
            device: DeviceLifetime {
                active: Arc::new(AtomicBool::new(true)),
                stop: Some(stop),
            },
            input: Input {
                rate: RATE,
                ring,
                status: Arc::new(AtomicU32::new(0)),
                producer_closed,
            },
            converter: None,
            buffer: vec![0.0; 4],
            last_input: Instant::now(),
        };
        let mut samples = Vec::new();
        {
            let finish = capture.finish(&mut samples);
            tokio::pin!(finish);
            assert!(futures::poll!(finish.as_mut()).is_pending());
            assert_eq!(
                stopped.try_recv(),
                Err(thread_channel::TryRecvError::Disconnected)
            );
            assert!(producer.push(0.25));
            drop(producer);
            finish.await?;
        }
        assert_eq!(samples, [pcm(0.25)]);
        Ok(())
    }
}
