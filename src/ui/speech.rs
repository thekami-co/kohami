mod call;
mod dictation;
mod settings;

use super::*;
use crate::voice::{
    Call, CallEvent, CallPhase, CallStatus, ComputeStatus, CustomVoice, Dictation, InstallProgress,
    InstallStage, Pack, Playback, RvcTuning, Voice, speech_segments, worker::Worker,
};
use gpui_kit::component::{
    Sizable, Theme,
    button::{Button, ButtonVariants},
};
use gpui_kit::prelude::FluentBuilder as _;

type AssistantVoice = (Voice, Option<(CustomVoice, RvcTuning)>);

impl Kohami {
    pub(super) fn watch_voice_compute(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(service) = &self.speech.service else {
            return;
        };
        let mut updates = service.subscribe_compute();
        cx.spawn_in(window, async move |weak, cx| {
            while updates.changed().await.is_ok() {
                let snapshot = updates.borrow_and_update().clone();
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |state, cx| {
                        state.speech.compute = snapshot;
                        cx.notify();
                    })
                });
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Dictation,
    Read(i64),
    Call,
}

#[derive(Clone, Copy)]
pub(super) enum DictationStatus<'a> {
    Starting,
    Recording(&'a Entity<Meter>),
    Transcribing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DictationSurface {
    Composer,
    Settings,
    Onboarding,
}

pub(super) fn voice_section(title: &'static str, action: Option<Button>, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(px(12.))
        .border_1()
        .border_color(p.line)
        .bg(p.surface)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(action),
        )
}

pub(super) fn progress_bytes(progress: InstallProgress) -> Option<String> {
    if progress.total > 0 {
        Some(format!(
            "{} / {} downloaded",
            download_size(progress.received),
            download_size(progress.total),
        ))
    } else {
        (progress.received > 0).then(|| format!("{} downloaded", download_size(progress.received)))
    }
}

enum DictationInstall {
    Idle,
    Running {
        cancel: CancellationToken,
        progress: InstallProgress,
    },
    Cancelled,
    Failed(String),
    Installed,
}

pub(super) struct Speech {
    pub(super) service: Option<Voice>,
    compute: ComputeStatus,
    dictation_offer: std::cell::OnceCell<Result<(u64, u64), String>>,
    live: Option<(Mode, CancellationToken)>,
    serial: u64,
    recording: Option<(CancellationToken, Entity<Meter>)>,
    call: Option<Call>,
    status: CallStatus,
    meter: Option<Entity<Meter>>,
    install: Option<(Pack, CancellationToken, InstallProgress)>,
    dictation_install: DictationInstall,
    pub dictated: bool,
}

impl Speech {
    pub fn new() -> Self {
        Self::with_service(store::data_dir().ok().map(Voice::new))
    }

    fn with_service(service: Option<Voice>) -> Self {
        Self {
            service,
            compute: ComputeStatus::default(),
            dictation_offer: std::cell::OnceCell::new(),
            live: None,
            serial: 0,
            recording: None,
            call: None,
            status: CallStatus::default(),
            meter: None,
            install: None,
            dictation_install: DictationInstall::Idle,
            dictated: false,
        }
    }
    pub fn active(&self) -> bool {
        self.live.is_some()
    }
    pub fn call_active(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|(mode, _)| *mode == Mode::Call)
    }
    pub fn dictating(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|(mode, _)| *mode == Mode::Dictation)
    }
    pub(super) fn dictation_status(&self) -> Option<DictationStatus<'_>> {
        if !self.dictating() {
            return None;
        }
        Some(match &self.recording {
            None => DictationStatus::Starting,
            Some((stop, _)) if stop.is_cancelled() => DictationStatus::Transcribing,
            Some((_, meter)) => DictationStatus::Recording(meter),
        })
    }
    pub(super) fn local_voice_offer(&self) -> Result<(u64, u64), &'static str> {
        self.service
            .as_ref()
            .ok_or("Kohami can’t access its data folder. Check your folder permissions.")?
            .offer(Pack::Supertonic)
            .map(|offer| (offer.download_bytes, offer.disk_bytes))
            .map_err(
                |_| "Local voice isn’t available in this build. Try the latest Kohami release.",
            )
    }

    pub(super) fn local_voice_ready(&self) -> bool {
        self.service
            .as_ref()
            .is_some_and(|voice| voice.ready(Pack::Supertonic))
    }

    pub(super) fn voice_installing(&self) -> bool {
        self.install.is_some()
    }

    pub(super) fn voice_chosen(&self) -> bool {
        self.dictation_installing()
            || self.voice_installing()
            || self.dictation_ready()
            || self.local_voice_ready()
    }

    pub(super) fn cancel_voice_install(&self) {
        if let Some((_, cancel, _)) = &self.install {
            cancel.cancel();
        }
    }

    pub fn dictation_ready(&self) -> bool {
        self.service.as_ref().is_some_and(Voice::dictation_ready)
    }
    fn dictation_offer(&self) -> &Result<(u64, u64), String> {
        self.dictation_offer.get_or_init(|| {
            self.service
                .as_ref()
                .ok_or_else(|| "The app data folder isn’t available.".to_owned())?
                .dictation_offer()
                .map(|offer| (offer.download_bytes, offer.disk_bytes))
                .map_err(|err| format!("{err:#}"))
        })
    }
    pub(super) fn invalidate_voice_offers(&mut self) {
        self.dictation_offer.take();
        self.dictation_install = DictationInstall::Idle;
    }
    pub(super) fn dictation_installing(&self) -> bool {
        matches!(self.dictation_install, DictationInstall::Running { .. })
    }
    pub fn cancel_dictation_install(&self) {
        if let DictationInstall::Running { cancel, .. } = &self.dictation_install {
            cancel.cancel();
        }
    }
    pub fn playing(&self, id: i64) -> bool {
        self.live
            .as_ref()
            .is_some_and(|(mode, _)| *mode == Mode::Read(id))
    }
    fn activate(&mut self, mode: Mode) -> (u64, CancellationToken) {
        self.serial += 1;
        let token = CancellationToken::new();
        self.live = Some((mode, token.clone()));
        (self.serial, token)
    }
}

pub(super) struct Meter {
    rms: f32,
    reduced: bool,
}
impl Render for Meter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = Theme::global(cx).link;
        let strength = if self.reduced {
            0.35
        } else {
            gpui_kit::base::motion::transition(
                "voice-level",
                (self.rms * 4.).clamp(0., 1.).sqrt(),
                gpui_kit::base::motion::Transition::new(Duration::from_millis(100)),
                window,
                cx,
            )
        };
        div().flex().items_center().gap(px(3.)).h(px(24.)).children(
            [0.4, 0.75, 1., 0.65, 0.35].map(|height| {
                div()
                    .w(px(3.))
                    .h(px(4. + height * strength * 18.))
                    .rounded(px(2.))
                    .bg(color)
            }),
        )
    }
}

impl Kohami {
    pub(super) fn stop_audio(&mut self) {
        if self.speech.call_active() && self.active.as_ref().is_some_and(|a| a.origin == "call") {
            self.stop_turn();
        }
        if let Some((_, cancel)) = self.speech.live.take() {
            cancel.cancel();
        }
        if let Some(call) = self.speech.call.take() {
            call.end();
        }
        self.speech.recording = None;
        self.speech.status = CallStatus::default();
        self.speech.serial += 1;
    }
    fn assistant_voice_for(
        &mut self,
        interactive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AssistantVoice> {
        if self.updates.updating_voice() {
            if interactive {
                self.open_settings(Section::Updates, window, cx);
            }
            return None;
        }
        let custom = if let Some(s) = self.settings.as_ref().filter(|s| s.rvc_enabled) {
            let Some(voice) = s.rvc_model.as_deref().and_then(settings::resolve_voice) else {
                if interactive {
                    self.open_settings(Section::Voice, window, cx);
                }
                return None;
            };
            Some((voice, s.rvc_tuning))
        } else {
            None
        };
        let pack = if custom.is_some() {
            Pack::Rvc
        } else {
            Pack::Supertonic
        };
        let Some(service) = self.speech.service.as_ref() else {
            self.show_toast(ToastKind::Error, "The app data folder isn’t available.", cx);
            return None;
        };
        if service.ready(pack) {
            return Some((service.clone(), custom));
        }
        if interactive {
            if self.speech.voice_installing() {
                self.open_settings(Section::Voice, window, cx);
            } else {
                self.open_modal(Modal::InstallVoice(pack), window, cx);
            }
        }
        None
    }
    pub(super) fn voice_offer(
        &self,
        pack: Pack,
    ) -> (&'static str, String, &'static str, bool, &'static str) {
        let (name, privacy) = match pack {
            Pack::Supertonic => (
                "Install Supertonic 3?",
                "Supertonic runs on this device. Reply text is not sent to a service.",
            ),
            Pack::Rvc => (
                "Install RVC voice support?",
                "Supertonic reads replies in your custom voice. Speech stays on this device.",
            ),
        };
        let Some(service) = self.speech.service.as_ref() else {
            return (
                name,
                "The app data folder isn’t available.".into(),
                "",
                false,
                "",
            );
        };
        match service.offer(pack) {
            Ok(offer) => {
                let source = match pack {
                    Pack::Supertonic => "Supertonic 3 (Open RAIL-M).",
                    Pack::Rvc => "Supertonic 3 (Open RAIL-M), ContentVec and RMVPE (MIT).",
                };
                (
                    name,
                    format!(
                        "Download: {:.0} MB · Required disk space: {:.0} MB.\n{privacy}\n{source}",
                        offer.download_bytes as f64 / 1e6,
                        offer.disk_bytes as f64 / 1e6
                    ),
                    "Install",
                    false,
                    "",
                )
            }
            Err(e) => (name, e.to_string(), "", false, ""),
        }
    }
    pub(super) fn install_voice(
        &mut self,
        pack: Pack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.speech.service.clone() else {
            return;
        };
        if self.saving_before_close
            || self.speech.install.is_some()
            || self.updates.updating_voice()
        {
            return;
        }
        if let Some(setup) = self.onboarding.as_mut() {
            setup.voice_error = None;
        }
        self.stop_audio();
        let token = CancellationToken::new();
        self.speech.install = Some((pack, token.clone(), InstallProgress::default()));
        self.updates.invalidate_voice_offer();
        let (send, mut recv) = tokio::sync::watch::channel(InstallProgress::default());
        let task = self
            .runtime
            .spawn(async move { service.install(pack, token, send).await });
        cx.spawn_in(window, async move |weak, cx| {
            while recv.changed().await.is_ok() {
                let progress = *recv.borrow_and_update();
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |s, cx| {
                        if let Some((_, _, current)) = &mut s.speech.install {
                            *current = progress;
                        }
                        cx.notify();
                    })
                });
            }
            let result = task.await;
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| {
                    let cancelled = s
                        .speech
                        .install
                        .take()
                        .is_some_and(|(_, token, _)| token.is_cancelled());
                    if pack == Pack::Supertonic && let Some(setup) = s.onboarding.as_mut() {
                        if !matches!(result, Ok(Ok(()))) {
                            setup.voice_offer = s.speech.local_voice_offer();
                            if !cancelled {
                                setup.voice_error = Some(
                                    "Couldn’t download spoken replies. Check your connection and free space, then retry.",
                                );
                            }
                        }
                        cx.notify();
                        return;
                    }
                    match result {
                        Ok(Ok(())) => s.show_toast(
                            ToastKind::Success,
                            match pack {
                                Pack::Supertonic => "Local voice installed.",
                                Pack::Rvc => "RVC voice support installed.",
                            },
                            cx,
                        ),
                        Ok(Err(_)) if cancelled => cx.notify(),
                        _ if pack == Pack::Supertonic => s.show_toast(
                            ToastKind::Error,
                            "Couldn’t install local voice. Check your connection and free disk space, then retry in Settings → Voice & audio.",
                            cx,
                        ),
                        Ok(Err(e)) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                        Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                    }
                })
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn read_aloud(
        &mut self,
        id: i64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.speech.playing(id) {
            self.stop_audio();
            cx.notify();
            return;
        }
        if self.speech.call_active() || self.speech.dictating() {
            return;
        }
        if let Some(voice) = self.assistant_voice_for(true, window, cx) {
            self.play_text(id, text, voice, window, cx);
        }
    }
    pub(super) fn autoplay_reply(
        &mut self,
        id: i64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.speech.active()
            && let Some(voice) = self.assistant_voice_for(false, window, cx)
        {
            self.play_text(id, text, voice, window, cx);
        }
    }
    fn play_text(
        &mut self,
        id: i64,
        text: String,
        (service, custom): AssistantVoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_audio();
        let (serial, cancel) = self.speech.activate(Mode::Read(id));
        self.run(
            window,
            cx,
            async move {
                let prose = speech_segments(&text);
                if prose.is_empty() {
                    return Ok(());
                }
                let worker = service.worker_with_cancel(custom, &cancel).await?;
                let mut playback = Playback::start().await?;
                for sentence in prose {
                    worker.speak(sentence, &cancel, &mut playback).await?;
                }
                playback.drain(&cancel).await
            },
            move |s, r: anyhow::Result<()>, _, cx| {
                if serial == s.speech.serial {
                    s.speech.live = None;
                    if let Err(e) = r {
                        s.show_toast(ToastKind::Error, format!("Couldn’t play speech: {e}"), cx);
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }
}
