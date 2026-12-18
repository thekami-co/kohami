use super::*;
use gpui_kit::base::Disableable as _;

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
                            DictationInstall::Failed(error) => {
                                s.show_toast(
                                    ToastKind::Error,
                                    format!("Couldn’t install voice input: {error}"),
                                    cx,
                                );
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
        settings: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !settings && !self.speech.dictation_installing() {
            return None;
        }
        let ready = self.speech.dictation_ready();
        let text: SharedString;
        let mut action = None;
        let mut error = None;
        let mut progress_bar = None;
        let mut bytes = None;
        match &self.speech.dictation_install {
            DictationInstall::Idle | DictationInstall::Installed if ready => {
                text = "Ready. Use the microphone in chat to dictate an editable draft.".into();
            }
            DictationInstall::Idle | DictationInstall::Installed => {
                text =
                    "Dictate an editable draft without sending microphone audio off this device."
                        .into();
            }
            DictationInstall::Running { cancel, progress } => {
                text = if cancel.is_cancelled() {
                    "Cancelling…"
                } else {
                    match progress.stage {
                        InstallStage::Checking => "Checking voice input files…",
                        InstallStage::Downloading => "Downloading the voice input model…",
                        InstallStage::Loading => "Loading voice input…",
                        InstallStage::Installed => "Voice input installed.",
                    }
                }
                .into();
                if progress.total != 0 || progress.received != 0 {
                    bytes = Some(if progress.total > 0 {
                        format!(
                            "{} / {} downloaded",
                            download_size(progress.received),
                            download_size(progress.total),
                        )
                    } else {
                        format!("{} downloaded", download_size(progress.received))
                    });
                }
                progress_bar = crate::ui::render::install_progress_bar(*progress, p);
                if !cancel.is_cancelled() {
                    action = Some(
                        Button::new("cancel-dictation-download")
                            .ghost()
                            .small()
                            .label("Cancel download")
                            .on_click(cx.listener(|s, _, _, c| {
                                s.speech.cancel_dictation_install();
                                c.notify();
                            })),
                    );
                }
            }
            DictationInstall::Cancelled => {
                text = "Download cancelled. You can retry whenever you’re ready.".into();
            }
            DictationInstall::Failed(message) => {
                text =
                    "Voice input couldn’t be set up. Check the details below, then retry.".into();
                error = Some(message.clone());
            }
        }
        let size = if !self.speech.dictation_installing() {
            match self.speech.dictation_offer() {
                Ok((download, disk)) => {
                    let retry = matches!(
                        self.speech.dictation_install,
                        DictationInstall::Cancelled | DictationInstall::Failed(_)
                    );
                    action = Some(
                        Button::new("download-dictation")
                            .disabled(self.updates.updating_voice())
                            .when(ready && !retry, |b| b.ghost())
                            .when(!ready || retry, |b| b.primary())
                            .small()
                            .label(if retry {
                                "Retry download"
                            } else if ready {
                                "Repair voice input"
                            } else {
                                "Download voice input"
                            })
                            .on_click(cx.listener(|s, _, w, c| s.install_dictation(w, c))),
                    );
                    (!ready).then(|| dictation_size(*download, *disk))
                }
                Err(offer_error) => {
                    if error.is_none() {
                        error = Some(offer_error.clone());
                    }
                    None
                }
            }
        } else {
            None
        };
        Some(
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
                                .child("Voice input"),
                        )
                        .children(action),
                )
                .child(div().text_size(px(13.)).text_color(p.muted).child(text))
                .children(progress_bar)
                .when_some(size.or(bytes), |d, detail| {
                    d.child(div().text_size(px(12.)).text_color(p.muted).child(detail))
                })
                .when_some(error, |d, message| {
                    d.child(div().text_size(px(13.)).text_color(p.danger).child(message))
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
