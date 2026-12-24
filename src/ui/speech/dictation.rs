use super::*;
use gpui_kit::{base::Disableable as _, component::live_region::LiveRegion};

const DOWNLOAD_ERROR: &str =
    "Couldn’t download voice input. Check your connection and free space, then retry.";

enum DictationView<'a> {
    Running(&'a CancellationToken, InstallProgress),
    Ready,
    Offer {
        download: u64,
        disk: u64,
        action: DictationAction,
    },
    Unavailable(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DictationAction {
    Download,
    Repair,
    Retry,
}

impl DictationInstall {
    fn view<'a>(
        &'a self,
        surface: DictationSurface,
        ready: bool,
        offer: impl FnOnce() -> &'a Result<(u64, u64), String>,
    ) -> Option<DictationView<'a>> {
        if let Self::Running { cancel, progress } = self {
            return Some(DictationView::Running(cancel, *progress));
        }
        match surface {
            DictationSurface::Composer => return None,
            DictationSurface::Onboarding if ready => return Some(DictationView::Ready),
            _ => {}
        }
        Some(match offer().as_ref() {
            Ok(&(download, disk)) => DictationView::Offer {
                download,
                disk,
                action: match self {
                    Self::Cancelled | Self::Failed(_) => DictationAction::Retry,
                    _ if ready => DictationAction::Repair,
                    _ => DictationAction::Download,
                },
            },
            Err(message) => DictationView::Unavailable(message),
        })
    }
}

impl Kohami {
    pub(in crate::ui) fn install_dictation(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saving_before_close
            || self.updates.updating_voice()
            || matches!(
                self.speech.dictation_install,
                DictationInstall::Running { .. }
            )
        {
            return;
        }
        let download_bytes = match self.speech.dictation_offer() {
            Ok((download, _)) => *download,
            Err(error) => {
                self.speech.dictation_install = DictationInstall::Failed(error.clone());
                cx.notify();
                return;
            }
        };
        let Some(service) = self.speech.service.clone() else {
            return;
        };
        let cancel = CancellationToken::new();
        let progress = InstallProgress {
            total: download_bytes,
            ..InstallProgress::default()
        };
        self.updates.invalidate_voice_offer();
        self.speech.dictation_install = DictationInstall::Running {
            cancel: cancel.clone(),
            progress,
        };
        let (send, mut recv) = tokio::sync::watch::channel(progress);
        let task = self.runtime.spawn({
            let cancel = cancel.clone();
            async move { service.install_dictation(cancel, send).await }
        });
        cx.spawn_in(window, async move |weak, cx| {
            while recv.changed().await.is_ok() {
                let update = *recv.borrow_and_update();
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |s, cx| {
                        if let DictationInstall::Running { progress, .. } =
                            &mut s.speech.dictation_install
                        {
                            *progress = update;
                            cx.notify();
                        }
                    })
                });
            }
            let result = task.await;
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| {
                    s.speech.dictation_offer.take();
                    s.speech.dictation_install = match result {
                        Ok(Ok(())) => DictationInstall::Installed,
                        _ if cancel.is_cancelled() => DictationInstall::Cancelled,
                        Ok(Err(error)) => DictationInstall::Failed(format!("{error:#}")),
                        Err(error) => DictationInstall::Failed(error.to_string()),
                    };
                    if matches!(s.surface, Surface::Chat) && s.onboarding.is_none() {
                        match &s.speech.dictation_install {
                            DictationInstall::Installed => {
                                s.show_toast(ToastKind::Success, "Voice input installed.", cx);
                            }
                            DictationInstall::Failed(_) => {
                                s.show_toast(ToastKind::Error, DOWNLOAD_ERROR, cx);
                            }
                            _ => {}
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::ui) fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.speech.dictating() {
            if let Some((stop, _)) = &self.speech.recording {
                stop.cancel();
            } else {
                self.stop_audio();
            }
            cx.notify();
            return;
        }
        if self.loading_page || self.saving_before_close {
            return;
        }
        if self.updates.updating_voice() {
            self.open_settings(Section::Updates, window, cx);
            return;
        }
        if !self.speech.dictation_ready()
            || matches!(
                self.speech.dictation_install,
                DictationInstall::Running { .. }
            )
        {
            self.open_settings(Section::Voice, window, cx);
            return;
        }
        if self.speech.active() {
            return;
        }
        let Some(service) = self.speech.service.clone() else {
            return;
        };
        let (serial, cancel) = self.speech.activate(Mode::Dictation);
        self.run(
            window,
            cx,
            async move { service.dictation_worker(&cancel).await },
            move |s, result, window, cx| {
                if serial != s.speech.serial {
                    return;
                }
                match result {
                    Ok(worker) => s.capture_dictation(worker, serial, window, cx),
                    Err(error) => {
                        s.stop_audio();
                        s.show_toast(
                            ToastKind::Error,
                            format!("Couldn’t load voice input: {error:#}"),
                            cx,
                        );
                    }
                }
            },
        );
        cx.notify();
    }

    fn capture_dictation(
        &mut self,
        worker: Worker,
        serial: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((Mode::Dictation, cancel)) = self.speech.live.clone() else {
            return;
        };
        let stop = CancellationToken::new();
        let reduced = cx.reduce_motion();
        let (started, ready) = oneshot::channel::<tokio::sync::watch::Receiver<Option<f32>>>();
        let recording = stop.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(mut levels) = ready.await else { return };
            let Ok(Some(meter)) = weak.update(cx, |s, cx| {
                if serial != s.speech.serial {
                    return None;
                }
                let meter = cx.new(|_| Meter { rms: 0., reduced });
                s.speech.recording = Some((recording.clone(), meter.clone()));
                cx.notify();
                Some(meter)
            }) else {
                return;
            };
            while levels.changed().await.is_ok() {
                let Some(rms) = *levels.borrow_and_update() else {
                    // Automatic capture limit: show transcription just like a manual stop.
                    recording.cancel();
                    let _ = weak.update(cx, |s, cx| {
                        if serial == s.speech.serial {
                            cx.notify();
                        }
                    });
                    break;
                };
                meter.update(cx, |meter, cx| {
                    meter.rms = rms;
                    cx.notify();
                });
            }
        })
        .detach();
        self.run(
            window,
            cx,
            async move {
                let mut capture = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(None),
                    result = Dictation::start(!reduced) => result?,
                };
                let _ = started.send(capture.levels());
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(None),
                    _ = stop.cancelled() => {},
                    _ = capture.completion() => {},
                }
                capture.finish(&worker, &cancel).await
            },
            move |s, result, window, cx| {
                if serial != s.speech.serial {
                    return;
                }
                s.stop_audio();
                match result {
                    Ok(Some(text)) => {
                        let intro = s.composer.read(cx).value();
                        let draft = if intro.trim().is_empty() {
                            text
                        } else {
                            format!("{intro} {text}")
                        };
                        s.speech.dictated = true;
                        s.composer.update(cx, |i, cx| {
                            i.set_value(draft, window, cx);
                            i.focus(window, cx);
                        });
                        s.draft_changed(cx);
                    }
                    Ok(None) => s.show_toast(ToastKind::Info, "No speech captured.", cx),
                    Err(error) => s.show_toast(
                        ToastKind::Error,
                        format!("Couldn’t transcribe: {error:#}"),
                        cx,
                    ),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(in crate::ui) fn render_dictation_install(
        &self,
        surface: DictationSurface,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let install = &self.speech.dictation_install;
        let ready = self.speech.dictation_ready();
        let view = install.view(surface, ready, || self.speech.dictation_offer())?;
        let setup = surface == DictationSurface::Onboarding;
        let title = if setup {
            "Dictate messages"
        } else {
            "Voice input"
        };
        let mut action = None;
        let mut progress_bar = None;
        let mut detail = None;
        let mut error = None;
        let text = match view {
            DictationView::Running(cancel, progress) => {
                detail = progress_bytes(progress);
                progress_bar = crate::ui::render::install_progress_bar(progress, p);
                if cancel.is_cancelled() {
                    "Cancelling voice input download…"
                } else {
                    action = Some(
                        Button::new("cancel-dictation-download")
                            .ghost()
                            .when(setup, |b| b.h(px(36.)).px_3())
                            .when(!setup, |b| b.small())
                            .label(if setup { "Cancel" } else { "Cancel download" })
                            .accessibility_label("Cancel voice input download")
                            .on_click(cx.listener(|s, _, _, c| {
                                s.speech.cancel_dictation_install();
                                c.notify();
                            })),
                    );
                    match progress.stage {
                        InstallStage::Checking => "Checking voice input files…",
                        InstallStage::Downloading => "Downloading the voice input model…",
                        InstallStage::Loading => "Loading voice input…",
                        InstallStage::Installed => "Voice input installed.",
                    }
                }
            }
            DictationView::Ready => "Ready. Use the microphone in chat to dictate a draft.",
            DictationView::Unavailable(message) => {
                if !setup {
                    error = Some(message);
                }
                "Voice input isn’t available right now."
            }
            DictationView::Offer {
                download,
                disk,
                action: kind,
            } => {
                if !ready {
                    detail = Some(dictation_size(download, disk));
                }
                let (label, accessible) = match kind {
                    DictationAction::Download => ("Download voice input", "Download voice input"),
                    DictationAction::Repair => ("Repair voice input", "Repair voice input"),
                    DictationAction::Retry => ("Retry download", "Retry download of voice input"),
                };
                action = Some(
                    Button::new("download-dictation")
                        .disabled(self.updates.updating_voice() || (setup && self.saving_settings))
                        .when(setup, |b| b.outline().h(px(36.)).px_3())
                        .when(!setup, |b| {
                            if kind == DictationAction::Repair {
                                b.ghost().small()
                            } else {
                                b.primary().small()
                            }
                        })
                        .label(label)
                        .accessibility_label(accessible)
                        .on_click(cx.listener(|s, _, w, c| s.install_dictation(w, c))),
                );
                if let DictationInstall::Failed(message) = install {
                    error = Some(if setup { DOWNLOAD_ERROR } else { message });
                }
                match install {
                    DictationInstall::Cancelled => {
                        "Download cancelled. You can retry whenever you’re ready."
                    }
                    _ if setup => {
                        "Speak instead of typing. Review and edit the text before sending."
                    }
                    DictationInstall::Failed(_) => {
                        "Voice input couldn’t be set up. Check the details below, then retry."
                    }
                    _ if ready => "Ready. Use the microphone in chat to dictate an editable draft.",
                    _ => {
                        "Dictate an editable draft without sending microphone audio off this device."
                    }
                }
            }
        };
        Some(
            voice_section(title, action, p)
                .child(
                    LiveRegion::new("dictation-install-status", text)
                        .text_size(px(13.))
                        .text_color(p.muted),
                )
                .children(progress_bar)
                .when_some(detail, |d, text| {
                    d.child(div().text_size(px(12.)).text_color(p.muted).child(text))
                })
                .when_some(error, |d, message| {
                    d.child(
                        LiveRegion::new("dictation-install-error", message.to_owned())
                            .text_size(px(13.))
                            .text_color(p.danger),
                    )
                }),
        )
    }
}

fn dictation_size(download: u64, disk: u64) -> String {
    format!(
        "NVIDIA Parakeet V3, quantized by Handy (CC BY 4.0).\n{} download · up to {} free storage required.",
        download_size(download),
        download_size(disk)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn only_settings_offers_repair_and_composer_only_shows_progress() {
        let idle = DictationInstall::Idle;
        let offer = Ok((12, 34));
        assert!(matches!(
            idle.view(DictationSurface::Onboarding, false, || &offer),
            Some(DictationView::Offer {
                download: 12,
                disk: 34,
                action: DictationAction::Download,
            })
        ));
        assert!(matches!(
            idle.view(DictationSurface::Settings, true, || &offer),
            Some(DictationView::Offer {
                action: DictationAction::Repair,
                ..
            })
        ));
        for state in [idle, DictationInstall::Installed] {
            assert!(matches!(
                state.view(DictationSurface::Onboarding, true, || unreachable!()),
                Some(DictationView::Ready)
            ));
            assert!(
                state
                    .view(DictationSurface::Composer, false, || unreachable!())
                    .is_none()
            );
        }
        let unavailable = Err("unavailable".to_owned());
        assert!(matches!(
            DictationInstall::Idle.view(DictationSurface::Onboarding, false, || &unavailable),
            Some(DictationView::Unavailable(_))
        ));
    }

    #[test]
    fn retry_after_failure_or_cancel_does_not_require_a_second_feature() {
        let offer = Ok((7, 9));
        for state in [
            DictationInstall::Failed("offline".into()),
            DictationInstall::Cancelled,
        ] {
            assert!(matches!(
                state.view(DictationSurface::Onboarding, false, || &offer),
                Some(DictationView::Offer {
                    action: DictationAction::Retry,
                    ..
                })
            ));
            assert!(
                state
                    .view(DictationSurface::Composer, false, || unreachable!())
                    .is_none()
            );
        }
    }

    #[test]
    fn inspecting_offers_does_not_start_downloads_or_audio() {
        let unavailable = Speech::with_service(None);
        assert!(unavailable.local_voice_offer().is_err());
        assert!(unavailable.dictation_offer().is_err());
        let profile = tempfile::tempdir().unwrap();
        let speech = Speech::with_service(Some(Voice::new(profile.path().to_owned())));
        let (input, input_disk) = speech.dictation_offer().as_ref().unwrap();
        let (output, output_disk) = speech.local_voice_offer().unwrap();
        assert!(*input > 0 && input_disk >= input);
        assert!(output > 0 && output_disk >= output);
        assert!(!speech.voice_chosen());
        assert!(!speech.active());
    }

    #[test]
    fn cancelling_either_download_leaves_the_other_selected() {
        for cancel_input in [true, false] {
            let mut speech = Speech::with_service(None);
            assert!(!speech.voice_chosen());
            let input = CancellationToken::new();
            let output = CancellationToken::new();
            let progress = InstallProgress::default();
            speech.dictation_install = DictationInstall::Running {
                cancel: input.clone(),
                progress,
            };
            assert!(speech.voice_chosen());
            speech.install = Some((Pack::Supertonic, output.clone(), progress));
            for surface in [
                DictationSurface::Onboarding,
                DictationSurface::Composer,
                DictationSurface::Settings,
            ] {
                assert!(matches!(
                    speech
                        .dictation_install
                        .view(surface, false, || unreachable!()),
                    Some(DictationView::Running(..))
                ));
            }
            if cancel_input {
                speech.cancel_dictation_install();
                speech.dictation_install = DictationInstall::Cancelled;
            } else {
                speech.cancel_voice_install();
                speech.install = None;
            }
            assert_eq!(input.is_cancelled(), cancel_input);
            assert_eq!(output.is_cancelled(), !cancel_input);
            assert!(speech.voice_chosen());
        }
    }
}
