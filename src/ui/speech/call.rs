use super::*;

impl Kohami {
    pub(in crate::ui) fn start_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.speech.active() || self.active.is_some() {
            self.show_toast(
                ToastKind::Info,
                "Stop the current reply, recording or playback before starting a call.",
                cx,
            );
            return;
        }
        let Some((service, custom)) = self.assistant_voice_for(true, window, cx) else {
            return;
        };
        if !service.dictation_ready() {
            self.open_settings(Section::Voice, window, cx);
            return;
        }
        let Some(name) = self.current_model().map(|m| m.name.clone()) else {
            self.show_toast(
                ToastKind::Info,
                "Choose a local model before starting a call.",
                cx,
            );
            return;
        };
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            return;
        };
        let (serial, cancel) = self.speech.activate(Mode::Call);
        self.speech.status.phase = CallPhase::Preparing;
        self.speech.meter = Some(cx.new(|_| Meter {
            rms: 0.,
            reduced: self.settings.as_ref().is_some_and(|s| s.reduced_motion),
        }));
        self.run(
            window,
            cx,
            async move {
                ollama.validate(&name).await?;
                let speaker = service.worker_with_cancel(custom, &cancel).await?;
                let transcriber = service.dictation_worker(&cancel).await?;
                let (call, events) = Call::start(transcriber, speaker, cancel);
                Ok::<_, anyhow::Error>((call, events))
            },
            move |s, r, window, cx| {
                if serial != s.speech.serial {
                    return;
                }
                match r {
                    Ok((call, events)) => s.watch_call(call, events, serial, window, cx),
                    Err(e) => {
                        s.stop_audio();
                        s.show_toast(ToastKind::Error, format!("Couldn’t start call: {e}"), cx);
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn watch_call(
        &mut self,
        call: Call,
        mut events: mpsc::Receiver<CallEvent>,
        serial: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut status = call.status();
        self.speech.call = Some(call.clone());
        let runtime = self.runtime.clone();
        cx.spawn_in(window,async move|weak,cx|{
            loop{
                tokio::select! {
                    change=status.changed()=>{
                        if change.is_err(){break;}
                        let status=*status.borrow_and_update();
                        let _=cx.update(|_,cx|weak.update(cx,|s,cx|{
                            if s.speech.serial!=serial{return;}
                            let changed=s.speech.status.phase!=status.phase||s.speech.status.muted!=status.muted;
                            let previous=s.speech.status.rms;s.speech.status=status;
                            if (status.rms-previous).abs()>0.001&&let Some(meter)=&s.speech.meter{
                                meter.update(cx,|meter,cx|{if !meter.reduced{meter.rms=status.rms;cx.notify();}});
                            }
                            if changed{cx.notify();}
                        }));
                    }
                    event=events.recv()=> match event{
                        Some(CallEvent::Transcript{turn,text})=>{
                            let call=call.clone();
                            let send=runtime.spawn(async move{call.begin_reply(turn).await}).await;
                            if let Ok(Ok(send))=send{let _=cx.update(|w,cx|weak.update(cx,|s,cx|if s.speech.serial==serial{
                                s.start_turn(text,"call",None,None,Some(send),w,cx);
                            }));}
                        }
                        Some(CallEvent::Failed{phase,message})=>{
                            let _=cx.update(|_,cx|weak.update(cx,|s,cx|if s.speech.serial==serial{
                                s.stop_audio();
                                s.show_toast(
                                    ToastKind::Error,
                                    format!("Call ended during {}: {message}", phase_text(phase)),
                                    cx,
                                );
                            }));break;
                        }
                        None=>break,
                    }
                }
            }
        }).detach();
    }

    pub(in crate::ui) fn render_call(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let status = self.speech.status;
        let pending = self
            .active
            .as_ref()
            .is_some_and(|a| a.page == self.page && a.approval.is_some());
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .border_t_1()
            .border_color(p.line)
            .pt_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(self.speech.meter.clone())
                    .child(div().text_color(p.attention).child(if pending {
                        "Waiting for decision"
                    } else {
                        phase_text(status.phase)
                    }))
                    .when(status.muted, |r| {
                        r.child(div().text_color(p.muted).child("Mic muted"))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new("mute-call")
                            .ghost()
                            .small()
                            .icon(gpui_kit::component::Icon::empty().path(if status.muted {
                                "icons/mic-off.svg"
                            } else {
                                "icons/mic.svg"
                            }))
                            .label(if status.muted { "Unmute" } else { "Mute" })
                            .toggled(status.muted)
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(call) = &s.speech.call {
                                    call.mute(!s.speech.status.muted);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("end-call")
                            .danger()
                            .small()
                            .icon(gpui_kit::component::Icon::empty().path("icons/phone-off.svg"))
                            .label("End call")
                            .on_click(cx.listener(|s, _, w, c| {
                                s.stop_audio();
                                s.focus_composer(w, c);
                                c.notify();
                            })),
                    ),
            )
    }
}

fn phase_text(phase: CallPhase) -> &'static str {
    match phase {
        CallPhase::Idle => "Call ended",
        CallPhase::Preparing => "Preparing",
        CallPhase::Listening => "Listening",
        CallPhase::Transcribing => "Transcribing",
        CallPhase::Thinking => "Thinking",
        CallPhase::Speaking => "Speaking",
    }
}
