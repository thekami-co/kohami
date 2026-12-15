use std::{collections::VecDeque, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;
use webrtc_vad::{SampleRate, Vad, VadMode};

use super::{
    audio::{Capture, FRAME, MAX_SAMPLES, OutputMeter, Playback, rms},
    worker::Worker,
};

const PREROLL: usize = 10;
const SILENCE: usize = 35;
const DEVICE_CHECK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallPhase {
    #[default]
    Idle,
    Preparing,
    Listening,
    Transcribing,
    Thinking,
    Speaking,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CallStatus {
    pub phase: CallPhase,
    pub muted: bool,
    pub turn: u64,
    pub rms: f32,
}

pub enum CallEvent {
    Transcript { turn: u64, text: String },
    Failed { phase: CallPhase, message: String },
}

#[derive(Clone, Copy, Default)]
struct Mute {
    muted: bool,
    revision: u64,
}

type Begin = (u64, oneshot::Sender<mpsc::Sender<String>>);

#[derive(Clone)]
pub struct Call(Arc<Handle>);

struct Handle {
    stop: CancellationToken,
    status: watch::Receiver<CallStatus>,
    mute: watch::Sender<Mute>,
    begin: mpsc::Sender<Begin>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Call {
    /// The UI must validate the selected local model and reserve the chat/audio
    /// slot before starting. A call never navigates, submits drafts, or installs voice.
    pub fn start(
        transcriber: Worker,
        speaker: Worker,
        cancel: CancellationToken,
    ) -> (Self, mpsc::Receiver<CallEvent>) {
        let stop = cancel.child_token();
        let (event, events) = mpsc::channel(4);
        let (status_tx, status) = watch::channel(CallStatus {
            phase: CallPhase::Preparing,
            ..CallStatus::default()
        });
        let (mute, mute_rx) = watch::channel(Mute::default());
        let (begin, begin_rx) = mpsc::channel(2);
        let actor = Actor {
            transcriber,
            speaker,
            stop: stop.clone(),
            event,
            status: status_tx,
            mute: mute_rx,
            begin: begin_rx,
        };
        // libfvad owns a C pointer and is !Send. Keep it on this call thread
        // with the normal Tokio handle for channels, timers and inference.
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || runtime.block_on(actor.run()));
        (
            Self(Arc::new(Handle {
                stop,
                status,
                mute,
                begin,
            })),
            events,
        )
    }

    pub fn status(&self) -> watch::Receiver<CallStatus> {
        self.0.status.clone()
    }

    pub fn mute(&self, muted: bool) {
        self.0.mute.send_if_modified(|state| {
            if state.muted == muted {
                return false;
            }
            state.muted = muted;
            state.revision = state.revision.wrapping_add(1);
            true
        });
    }

    pub fn end(&self) {
        self.0.stop.cancel();
    }

    /// Claim a transcript before submitting it. If muted or ended before the
    /// claim, it is stale and must not be submitted. Send prose to the returned
    /// bounded channel; close it on success, or end the call on chat failure.
    pub async fn begin_reply(&self, turn: u64) -> Result<mpsc::Sender<String>> {
        let state = *self.0.status.borrow();
        ensure!(
            state.phase == CallPhase::Thinking && state.turn == turn,
            "This call transcript is no longer active."
        );
        let (tx, rx) = oneshot::channel();
        tokio::select! {
            biased;
            _ = self.0.stop.cancelled() => Err(anyhow!("The call has ended.")),
            sent = self.0.begin.send((turn, tx)) => sent.context("The call has ended."),
        }?;
        tokio::select! {
            biased;
            _ = self.0.stop.cancelled() => Err(anyhow!("The call has ended.")),
            reply = rx => reply.context("This call transcript is no longer active."),
        }
    }
}

struct Actor {
    transcriber: Worker,
    speaker: Worker,
    stop: CancellationToken,
    event: mpsc::Sender<CallEvent>,
    status: watch::Sender<CallStatus>,
    mute: watch::Receiver<Mute>,
    begin: mpsc::Receiver<Begin>,
}

impl Actor {
    async fn run(mut self) {
        let stop = self.stop.clone();
        let event = self.event.clone();
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            _ = event.closed() => Ok(()),
            result = self.run_session() => result,
        };
        if let Err(error) = result {
            let phase = self.status.borrow().phase;
            let _ = self.event.try_send(CallEvent::Failed {
                phase,
                message: format!("{error:#}"),
            });
        }
        self.status.send_replace(CallStatus::default());
    }

    async fn run_session(&mut self) -> Result<()> {
        let mut playback = Playback::start().await?;
        self.phase(CallPhase::Preparing);
        'turns: loop {
            let (samples, epoch) = self.listen(&playback).await?;
            self.phase(CallPhase::Transcribing);
            let text = {
                let stop = self.stop.child_token();
                let transcribe = self.transcriber.transcribe(samples, &stop);
                tokio::pin!(transcribe);
                let mut tick = interval(DEVICE_CHECK);
                loop {
                    tokio::select! {
                        biased;
                        _ = self.mute.changed() => { stop.cancel(); continue 'turns; }
                        text = &mut transcribe => break text?,
                        _ = tick.tick() => {
                            if let Err(error) = playback.check(&stop) {
                                stop.cancel();
                                return Err(error);
                            }
                        }
                    }
                }
            };
            if text.trim().is_empty() || self.mute.borrow().revision != epoch {
                continue;
            }
            playback.check(&self.stop)?;
            let turn = self.status.borrow().turn.wrapping_add(1);
            self.status.send_modify(|status| {
                status.turn = turn;
                status.phase = CallPhase::Thinking;
            });
            self.event
                .send(CallEvent::Transcript { turn, text })
                .await
                .context("The call view closed.")?;
            let Some(rx) = claim(turn, epoch, &mut self.mute, &mut self.begin, || {
                playback.check(&self.stop)
            })
            .await?
            else {
                continue;
            };
            self.reply(rx, &mut playback).await?;
        }
    }

    async fn listen(&mut self, playback: &Playback) -> Result<(Vec<i16>, u64)> {
        'reopen: loop {
            self.update_mute();
            let muted = self.mute.borrow_and_update().muted;
            if muted {
                self.phase(CallPhase::Listening);
                loop {
                    tokio::select! {
                        _ = self.mute.changed() => continue 'reopen,
                        _ = self.begin.recv() => (),
                        _ = tokio::time::sleep(DEVICE_CHECK) => playback.check(&self.stop)?,
                    }
                }
            }
            let epoch = self.mute.borrow().revision;
            let mut capture = tokio::select! {
                biased;
                _ = self.mute.changed() => continue 'reopen,
                capture = Capture::start() => capture?,
            };
            self.phase(CallPhase::Listening);
            let mut vad = Vad::new_with_rate_and_mode(SampleRate::Rate16kHz, VadMode::Aggressive);
            let mut endpoint = Endpoint::default();
            let mut frame = [0i16; FRAME];
            let mut buffered = 0;
            let mut tick = meter_tick();
            let mut accepted_level = 0.0;
            let mut captured = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    _ = self.mute.changed() => continue 'reopen,
                    _ = self.begin.recv() => (),
                    _ = tick.tick() => {
                        playback.check(&self.stop)?;
                        self.update_level(accepted_level);
                        accepted_level *= 0.6;
                    }
                    data = capture.read_into(&mut captured) => {
                        if !data? { return Err(anyhow!("The microphone closed. Reconnect it and retry the call.")); }
                        let mut data = captured.as_slice();
                        while !data.is_empty() {
                            let taken = (FRAME - buffered).min(data.len());
                            frame[buffered..buffered + taken].copy_from_slice(&data[..taken]);
                            buffered += taken;
                            data = &data[taken..];
                            if buffered == FRAME {
                                buffered = 0;
                                let voiced = vad.is_voice_segment(&frame).map_err(|()| anyhow!("Voice activity detection stopped. Restart the call."))?;
                                accepted_level = rms(&frame);
                                if let Some(samples) = endpoint.push(&frame, voiced) {
                                    return Ok((samples, epoch));
                                }
                            }
                        }
                        captured.clear();
                    }
                }
            }
        }
    }

    async fn reply(
        &mut self,
        mut rx: mpsc::Receiver<String>,
        playback: &mut Playback,
    ) -> Result<()> {
        let speaker = self.speaker.clone();
        let stop = self.stop.clone();
        let meter = playback.meter();
        let initial = meter.played();
        let mut tick = meter_tick();
        let play = async {
            while let Some(text) = rx.recv().await {
                speaker.speak(text, &stop, playback).await?;
            }
            playback.drain(&stop).await
        };
        tokio::pin!(play);
        loop {
            tokio::select! {
                result = &mut play => return result,
                _ = self.begin.recv() => (),
                _ = self.mute.changed() => self.update_mute(),
                _ = tick.tick() => self.update_playback(&meter, initial)?,
            }
        }
    }

    fn update_playback(&self, meter: &OutputMeter, initial: u64) -> Result<()> {
        meter.check()?;
        if meter.started_after(initial) && self.status.borrow().phase != CallPhase::Speaking {
            self.phase(CallPhase::Speaking);
        }
        self.update_level(meter.level());
        Ok(())
    }

    fn phase(&self, phase: CallPhase) {
        self.status.send_modify(|s| {
            s.phase = phase;
            s.rms = 0.0;
        });
    }

    fn update_mute(&self) {
        let muted = self.mute.borrow().muted;
        self.status.send_if_modified(|s| {
            if s.muted == muted {
                return false;
            }
            s.muted = muted;
            if !matches!(s.phase, CallPhase::Speaking | CallPhase::Thinking) {
                s.rms = 0.0;
            }
            true
        });
    }

    fn update_level(&self, rms: f32) {
        self.status.send_if_modified(|s| {
            let smooth = s.rms + (rms - s.rms) * if rms > s.rms { 0.65 } else { 0.25 };
            if (smooth - s.rms).abs() < 0.001 && (smooth > 0.004 || s.rms == 0.0) {
                return false;
            }
            s.rms = if smooth < 0.004 { 0.0 } else { smooth };
            true
        });
    }
}

async fn claim(
    turn: u64,
    epoch: u64,
    mute: &mut watch::Receiver<Mute>,
    begin: &mut mpsc::Receiver<Begin>,
    mut check_output: impl FnMut() -> Result<()>,
) -> Result<Option<mpsc::Receiver<String>>> {
    loop {
        if mute.borrow().revision != epoch {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = mute.changed() => return Ok(None),
            command = begin.recv() => {
                let Some((id, tx)) = command else { return Ok(None); };
                let mute = mute.borrow();
                if id == turn && !mute.muted && mute.revision == epoch {
                    let (speech, rx) = mpsc::channel(4);
                    if tx.send(speech).is_ok() { return Ok(Some(rx)); }
                }
            }
            _ = tokio::time::sleep(DEVICE_CHECK) => check_output()?,
        }
    }
}

fn meter_tick() -> tokio::time::Interval {
    let mut timer = interval(Duration::from_millis(34));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    timer
}

#[derive(Default)]
struct Endpoint {
    pre: VecDeque<[i16; FRAME]>,
    recent: u8,
    ending: usize,
    speech: Vec<i16>,
}

impl Endpoint {
    fn push(&mut self, frame: &[i16; FRAME], voiced: bool) -> Option<Vec<i16>> {
        if self.speech.is_empty() {
            if self.pre.len() == PREROLL {
                self.pre.pop_front();
            }
            self.pre.push_back(*frame);
            self.recent = (self.recent << 1 | u8::from(voiced)) & 0b11111;
            if self.recent.count_ones() >= 3 {
                self.speech.reserve(self.pre.len() * FRAME);
                for frame in &self.pre {
                    self.speech.extend_from_slice(frame);
                }
                self.pre.clear();
                self.ending = usize::from(!voiced);
            }
            return None;
        }

        self.speech.extend_from_slice(frame);
        self.ending = if voiced { 0 } else { self.ending + 1 };
        if self.ending < SILENCE && self.speech.len() < MAX_SAMPLES {
            return None;
        }
        self.ending = 0;
        self.recent = 0;
        Some(std::mem::take(&mut self.speech))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_silence_and_keeps_preroll_until_exact_endpoint() {
        let mut endpoint = Endpoint::default();
        for n in 0..50 {
            assert!(endpoint.push(&[n; FRAME], false).is_none());
        }
        for voiced in [true, false, true, false, true] {
            assert!(endpoint.push(&[100; FRAME], voiced).is_none());
        }
        for _ in 0..34 {
            assert!(endpoint.push(&[0; FRAME], false).is_none());
        }
        let samples = endpoint.push(&[0; FRAME], false).unwrap();
        assert_eq!(samples.len(), (10 + 35) * FRAME);
        assert_eq!(samples[0], 45);
        assert_eq!(samples[5 * FRAME], 100);
        assert!(endpoint.push(&[0; FRAME], false).is_none());
    }

    #[tokio::test]
    async fn rapid_mute_and_unmute_discards_unsubmitted_transcript() {
        let (mute, mut state) = watch::channel(Mute::default());
        let (begin, mut pending) = mpsc::channel(1);
        let (answer, accepted) = oneshot::channel();
        begin.try_send((1, answer)).unwrap();
        mute.send_replace(Mute {
            muted: true,
            revision: 1,
        });
        mute.send_replace(Mute {
            muted: false,
            revision: 2,
        });
        assert!(
            claim(1, 0, &mut state, &mut pending, || Ok(()))
                .await
                .unwrap()
                .is_none()
        );
        drop(pending);
        assert!(accepted.await.is_err());
    }

    #[tokio::test]
    async fn stale_turn_cannot_claim_the_next_reply_channel() {
        let (_mute, mut state) = watch::channel(Mute::default());
        let (begin, mut pending) = mpsc::channel(2);
        let (stale, rejected) = oneshot::channel();
        let (current, accepted) = oneshot::channel();
        begin.try_send((1, stale)).unwrap();
        begin.try_send((2, current)).unwrap();
        let mut speech = claim(2, 0, &mut state, &mut pending, || Ok(()))
            .await
            .unwrap()
            .unwrap();
        assert!(rejected.await.is_err());
        accepted
            .await
            .unwrap()
            .send("This is the current answer.".into())
            .await
            .unwrap();
        assert_eq!(
            speech.recv().await.as_deref(),
            Some("This is the current answer.")
        );
    }

    #[test]
    fn caps_continuous_speech_at_sixty_seconds() {
        let mut endpoint = Endpoint::default();
        for _ in 0..MAX_SAMPLES / FRAME - 1 {
            assert!(endpoint.push(&[1; FRAME], true).is_none());
        }
        assert_eq!(endpoint.push(&[1; FRAME], true).unwrap().len(), MAX_SAMPLES);
    }
}
