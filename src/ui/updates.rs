use super::*;
use crate::{
    updates::{self, Release},
    voice::{InstallProgress, InstallStage, Voice},
};
use tokio::{sync::watch, task::JoinHandle};

const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

pub(super) enum Offer {
    Desktop(Release),
    Voice(u64),
}

#[derive(Default)]
pub(super) enum Status {
    #[default]
    Idle,
    Checking {
        automatic: bool,
        cancel: CancellationToken,
    },
    Current,
    CheckFailed(String),
    Available(Offer),
    Installing {
        offer: Offer,
        cancel: CancellationToken,
        progress: InstallProgress,
    },
    Retry(Offer, Option<String>),
    Restart,
    VoiceUpdated,
}

#[derive(Default)]
pub(super) struct Updates {
    timer: Option<Task<()>>,
    pub status: Status,
    pub deferred: bool,
}

impl Updates {
    pub fn updating_voice(&self) -> bool {
        matches!(
            self.status,
            Status::Installing {
                offer: Offer::Voice(_),
                ..
            }
        )
    }

    pub fn cancel(&mut self) {
        match &self.status {
            Status::Installing { cancel, .. } => cancel.cancel(),
            Status::Checking { cancel, .. } => {
                cancel.cancel();
                self.status = Status::Idle;
            }
            _ => {}
        }
    }

    pub fn invalidate_voice_offer(&mut self) {
        if matches!(
            self.status,
            Status::Available(Offer::Voice(_)) | Status::Retry(Offer::Voice(_), _)
        ) {
            self.status = Status::Idle;
        }
    }
}

async fn check(voice: Option<Voice>) -> anyhow::Result<Option<Offer>> {
    // Prefer the new app's embedded catalog. A failed GitHub check must not hide
    // compatible updates for voice files already installed on this computer.
    let desktop = updates::check().await;
    if let Ok(Some(release)) = desktop {
        return Ok(Some(Offer::Desktop(release)));
    }
    if let Some(voice) = voice
        && let Some(bytes) = tokio::task::spawn_blocking(move || voice.update_offer()).await??
    {
        return Ok(Some(Offer::Voice(bytes)));
    }
    desktop?;
    Ok(None)
}

impl Kohami {
    pub(super) fn configure_updates(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.settings.as_ref().is_some_and(|s| s.auto_updates) {
            self.updates.timer = None;
            if matches!(
                self.updates.status,
                Status::Checking {
                    automatic: true,
                    ..
                }
            ) {
                self.updates.cancel();
            }
            if matches!(self.updates.status, Status::Available(_)) {
                self.updates.deferred = true;
            }
            return;
        }
        self.check_updates(true, window, cx);
        self.updates.timer = Some(cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor().timer(CHECK_INTERVAL).await;
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |s, cx| s.check_updates(true, window, cx))
                });
            }
        }));
    }

    pub(super) fn check_updates(
        &mut self,
        automatic: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving_before_close
            || matches!(
                self.updates.status,
                Status::Checking { .. } | Status::Installing { .. } | Status::Restart
            )
            || (automatic && !self.settings.as_ref().is_some_and(|s| s.auto_updates))
        {
            return;
        }
        let voice = self.speech.service.clone();
        let cancel = CancellationToken::new();
        self.updates.status = Status::Checking {
            automatic,
            cancel: cancel.clone(),
        };
        let pending = cancel.clone();
        self.run(
            window,
            cx,
            async move {
                tokio::select! {
                    biased;
                    _ = pending.cancelled() => None,
                    result = check(voice) => Some(result),
                }
            },
            move |s, result, _, cx| {
                let Some(result) = result.filter(|_| !cancel.is_cancelled()) else {
                    return;
                };
                s.updates.deferred = false;
                s.updates.status = match result {
                    Ok(Some(offer)) => Status::Available(offer),
                    Ok(None) => Status::Current,
                    Err(error) => Status::CheckFailed(error.to_string()),
                };
                if s.speech.voice_installing() || s.speech.dictation_installing() {
                    s.updates.invalidate_voice_offer();
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn update_blocked(&self) -> bool {
        self.speech.active() || self.speech.voice_installing() || self.speech.dictation_installing()
    }

    pub(super) fn install_update(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saving_before_close || self.update_blocked() {
            return;
        }
        let offer = match std::mem::take(&mut self.updates.status) {
            Status::Available(offer) | Status::Retry(offer, _) => offer,
            status => {
                self.updates.status = status;
                return;
            }
        };
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        match &offer {
            Offer::Desktop(release) => {
                let release = release.clone();
                let (tx, rx) = watch::channel((0, release.bytes));
                let task = self
                    .runtime
                    .spawn(async move { release.install(token, tx).await });
                self.watch_update(
                    task,
                    rx,
                    |(received, total)| InstallProgress {
                        received,
                        total,
                        stage: InstallStage::Downloading,
                    },
                    window,
                    cx,
                );
            }
            Offer::Voice(_) => {
                let voice = self
                    .speech
                    .service
                    .clone()
                    .expect("voice update has a service");
                let (tx, rx) = watch::channel(InstallProgress::default());
                let task = self
                    .runtime
                    .spawn(async move { voice.update(token, tx).await });
                self.watch_update(task, rx, std::convert::identity, window, cx);
            }
        }
        self.updates.deferred = false;
        self.updates.status = Status::Installing {
            offer,
            cancel,
            progress: InstallProgress::default(),
        };
        cx.notify();
    }

    fn watch_update<T: Copy + 'static>(
        &self,
        task: JoinHandle<anyhow::Result<()>>,
        mut progress: watch::Receiver<T>,
        convert: fn(T) -> InstallProgress,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            while progress.changed().await.is_ok() {
                let value = convert(*progress.borrow_and_update());
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |s, cx| {
                        if let Status::Installing { progress, .. } = &mut s.updates.status {
                            *progress = value;
                            cx.notify();
                        }
                    })
                });
            }
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(std::convert::identity);
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| {
                    let Status::Installing { offer, cancel, .. } =
                        std::mem::take(&mut s.updates.status)
                    else {
                        return;
                    };
                    s.updates.deferred = false;
                    s.updates.status = match result {
                        Ok(()) if matches!(offer, Offer::Desktop(_)) => Status::Restart,
                        Ok(()) => {
                            s.speech.invalidate_voice_offers();
                            s.show_toast(ToastKind::Success, "Voice files updated.", cx);
                            Status::VoiceUpdated
                        }
                        Err(_) if cancel.is_cancelled() => {
                            s.updates.deferred = true;
                            Status::Retry(offer, None)
                        }
                        Err(error) => Status::Retry(offer, Some(error.to_string())),
                    };
                    cx.notify();
                })
            });
        })
        .detach();
    }
}
