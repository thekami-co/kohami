use super::*;
use gpui_kit::{base::Disableable as _, component::live_region::LiveRegion};

impl SetupStep {
    const ALL: [Self; 3] = [Self::Ollama, Self::Agent, Self::Voice];

    fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::Agent => "Your agent",
            Self::Voice => "Voice",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Ollama => "icons/cpu.svg",
            Self::Agent => "icons/square-pen.svg",
            Self::Voice => "icons/volume-2.svg",
        }
    }

    fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Ollama => (
                "Connect to Ollama",
                "Ollama runs the model that powers your chats, right on this computer.",
            ),
            Self::Agent => (
                "Name your agent",
                "Choose a name, add a picture, and write optional instructions.",
            ),
            Self::Voice => (
                "Give your assistant a voice",
                "Kohami can read replies aloud offline using your CPU. No GPU required.",
            ),
        }
    }
}

impl DownloadTarget {
    const ALL: [Self; 3] = [Self::Windows, Self::Mac, Self::Linux];

    fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }

    fn guide(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Windows => (
                "Windows",
                "https://ollama.com/download/windows",
                "Run the installer, then open Ollama from the Start menu.",
            ),
            Self::Mac => (
                "macOS",
                "https://ollama.com/download/mac",
                "Install Ollama, then open it from Applications.",
            ),
            Self::Linux => (
                "Linux",
                "https://ollama.com/download/linux",
                "Follow the Linux install guide, then start Ollama.",
            ),
        }
    }
}

impl Kohami {
    pub(in crate::ui) fn begin_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_agent_fields(window, cx);
        self.onboarding = Some(Onboarding {
            step: SetupStep::Ollama,
            target: DownloadTarget::current(),
            ollama: OllamaCheck::Checking,
            voice_offer: self.speech.local_voice_offer(),
            voice_error: None,
            focus: cx.focus_handle(),
            transition: 0,
            error: None,
        });
        self.focus_onboarding(window, cx);
        self.check_ollama(window, cx);
    }

    fn focus_onboarding(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(setup) = &self.onboarding {
            let focus = setup.focus.clone();
            window.defer(cx, move |w, c| focus.focus(w, c));
        }
    }

    fn check_ollama(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.onboarding.as_mut() else {
            return;
        };
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            setup.ollama = OllamaCheck::Unavailable;
            cx.notify();
            return;
        };
        setup.ollama = OllamaCheck::Checking;
        self.models.clear();
        self.model_error = None;
        self.run(
            window,
            cx,
            async move { ollama.local_status().await },
            |state, status, w, c| {
                if let Some(setup) = state.onboarding.as_mut() {
                    setup.ollama = OllamaCheck::Checked(status);
                    if status == LocalStatus::Running {
                        state.refresh_models(w, c);
                    }
                    c.notify();
                }
            },
        );
        cx.notify();
    }

    fn change_setup_step(&mut self, step: SetupStep, window: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.onboarding.as_mut() else {
            return;
        };
        if setup.step == step || self.saving_settings {
            return;
        }
        if setup.step == SetupStep::Agent
            && step == SetupStep::Voice
            && self.agent_name.read(cx).value().trim().is_empty()
        {
            setup.error = Some("Enter an agent name.".into());
            self.agent_name
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            setup.step = step;
            setup.transition += 1;
            setup.error = None;
            self.focus_onboarding(window, cx);
        }
        cx.notify();
    }

    fn finish_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_settings || self.saving_before_close {
            return;
        }
        let (Some(setup), Some(db)) = (self.onboarding.as_mut(), self.db.clone()) else {
            return;
        };
        setup.error = None;
        let name = self.agent_name.read(cx).value().trim().to_owned();
        let instructions = self.instructions.read(cx).value().to_string();
        let avatar = self.agent_avatar.as_ref().map(|a| a.png.clone());
        let model = self
            .current_model()
            .or_else(|| self.models.first())
            .map(|m| m.name.clone());
        self.saving_settings = true;
        self.run(window, cx, async move {
            db.call(move |c| store::complete_onboarding(c, |s| {
                s.name = name;
                s.system_prompt = instructions;
                s.avatar_png = avatar;
                if model.is_some() {
                    s.model = model;
                }
            })).await
        }, |state, result, w, c| {
            state.saving_settings = false;
            match result {
                Ok(settings) => {
                    state.apply_saved_settings(settings, w, c);
                    let setup = state.onboarding.take().expect("onboarding is saving");
                    state.configure_updates(w, c);
                    state.agent_avatar = None;
                    if setup.ollama != OllamaCheck::Checked(LocalStatus::Running) {
                        state.refresh_models(w, c);
                    } else if state.current_model().is_none()
                        && let Some(model) = state.models.first()
                    {
                        state.select_model(Some(model.name.clone()), w, c);
                    }
                    state.focus_composer(w, c);
                }
                Err(_) => {
                    if let Some(setup) = state.onboarding.as_mut() {
                        setup.error = Some("Couldn’t save setup. Check that your app data folder is writable, then try again.".into());
                    }
                }
            }
            c.notify();
        });
        cx.notify();
    }

    pub(super) fn render_onboarding(
        &self,
        setup: &Onboarding,
        p: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wide = window.viewport_size().width >= px(860.);
        let roomy = wide && window.viewport_size().height >= px(640.);
        let (title, intro) = setup.step.copy();
        let heading = col()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(if roomy { 36. } else { 28. }))
                    .line_height(px(if roomy { 44. } else { 36. }))
                    .child(title),
            )
            .child(sub(intro, p).text_size(px(15.)).line_height(px(22.)));
        let heading = panel_entrance(heading, ("setup-heading", setup.transition));
        let controls = match setup.step {
            SetupStep::Ollama => self.render_ollama_setup(setup, p, cx),
            SetupStep::Agent => self.render_agent_setup(setup, p, cx),
            SetupStep::Voice => self.render_voice_setup(setup, p, cx),
        };
        let (action, skip) = match setup.step {
            SetupStep::Ollama if self.models.is_empty() => ("Set up later", true),
            SetupStep::Ollama | SetupStep::Agent => ("Continue", false),
            SetupStep::Voice if self.saving_settings => ("Saving setup…", false),
            SetupStep::Voice
                if self.speech.local_voice_ready() || self.speech.voice_installing() =>
            {
                ("Open chat", false)
            }
            SetupStep::Voice => ("Skip for now", true),
        };
        let step = setup.step;
        let footer = row()
            .justify_end()
            .gap_3()
            .border_t_1()
            .border_color(p.line)
            .pt_3()
            .when(step != SetupStep::Ollama, |d| {
                d.child(
                    setup_button("setup-back", "Back")
                        .ghost()
                        .disabled(self.saving_settings || self.agent_image_task.is_some())
                        .on_click(cx.listener(move |state, _, w, c| {
                            state.change_setup_step(
                                if step == SetupStep::Agent {
                                    SetupStep::Ollama
                                } else {
                                    SetupStep::Agent
                                },
                                w,
                                c,
                            );
                        })),
                )
            })
            .child(
                setup_button("setup-next", action)
                    .when(skip, |b| b.outline())
                    .when(!skip, |b| b.primary())
                    .icon(Icon::empty().path("icons/arrow-right.svg"))
                    .disabled(
                        self.saving_settings
                            || self.agent_image_task.is_some()
                            || (step == SetupStep::Ollama && setup.ollama == OllamaCheck::Checking),
                    )
                    .on_click(cx.listener(move |state, _, w, c| match step {
                        SetupStep::Ollama => state.change_setup_step(SetupStep::Agent, w, c),
                        SetupStep::Agent => state.change_setup_step(SetupStep::Voice, w, c),
                        SetupStep::Voice => state.finish_onboarding(w, c),
                    })),
            );
        let index = step as usize + 1;
        let split = wide && roomy;
        let rail = col()
            .w(px(300.))
            .flex_shrink_0()
            .bg(p.rail)
            .border_r_1()
            .border_color(p.line)
            .px(px(28.))
            .py(px(32.))
            .gap(px(28.))
            .child(
                row()
                    .gap_3()
                    .child(agent_mark(p, 36., "Kohami", None))
                    .child(
                        col()
                            .gap_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Kohami"))
                            .child(sub("First-run setup", p)),
                    ),
            )
            .child(
                col()
                    .flex_1()
                    .justify_center()
                    .gap_3()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(25.))
                            .line_height(px(32.))
                            .child("Ready for your first chat?"),
                    )
                    .child(sub(
                        "Connect a local model, name your assistant, and set up voice if you want.",
                        p,
                    )),
            )
            .child(col().gap_2().children(SetupStep::ALL.map(|item| {
                let current = step == item;
                row()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .when(current, |d| d.bg(p.surface).border_1().border_color(p.line))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(32.))
                            .rounded(px(8.))
                            .bg(if current {
                                p.accent.opacity(0.14)
                            } else {
                                p.surface
                            })
                            .text_color(if current { p.accent } else { p.muted })
                            .child(Icon::empty().path(item.icon()).size(px(16.))),
                    )
                    .child(
                        div()
                            .font_weight(if current {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if current { p.ink } else { p.muted })
                            .child(item.label()),
                    )
            })));
        let main = col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .px(px(if roomy { 64. } else { 24. }))
            .py(px(if roomy { 40. } else { 16. }))
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .flex_shrink_0()
                    .when(!split, |d| {
                        d.child(
                            row()
                                .gap_2()
                                .child(agent_mark(p, 28., "Kohami", None))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("Kohami")),
                        )
                    })
                    .child(
                        LiveRegion::new("setup-step", format!("{index} of 3"))
                            .text_color(p.muted)
                            .text_size(px(12.)),
                    ),
            )
            .when(!split, |d| {
                d.child(
                    row()
                        .gap_2()
                        .flex_shrink_0()
                        .children(SetupStep::ALL.map(|item| {
                            div()
                                .flex_1()
                                .h(px(3.))
                                .rounded_full()
                                .bg(if (item as usize) < index {
                                    p.accent
                                } else {
                                    p.line
                                })
                        })),
                )
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .max_w(px(if wide { 640. } else { 560. }))
                    .mx_auto()
                    .justify_center()
                    .gap_2()
                    .child(
                        col()
                            .id(("setup-scroll", setup.transition))
                            .overflow_y_scroll()
                            .max_h(px(if roomy { 520. } else { 320. }))
                            .min_h_0()
                            .px_1()
                            .gap(px(if roomy { 24. } else { 12. }))
                            .child(heading)
                            .child(controls)
                            .when(step == SetupStep::Voice, |d| {
                                d.children(setup.error.as_ref().map(|e| {
                                    LiveRegion::new("setup-error", e.clone()).text_color(p.danger)
                                }))
                            }),
                    )
                    .child(footer.flex_shrink_0()),
            );
        let stage = div()
            .track_focus(&setup.focus)
            .flex()
            .size_full()
            .bg(p.canvas)
            .when(split, |d| d.child(rail))
            .child(main);
        div()
            .flex()
            .items_center()
            .justify_center()
            .size_full()
            .child(stage)
            .into_any_element()
    }

    fn render_voice_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::voice::Pack;

        let card = col()
            .rounded(px(12.))
            .border_1()
            .border_color(p.line)
            .bg(p.surface);
        let body = col().gap_2();
        if let Some((details, cancel, progress)) = self.voice_install_controls(Pack::Supertonic, cx)
        {
            return body
                .child(
                    card.child(setting(
                        p,
                        "Local voice",
                        details,
                        cancel.ghost().h(px(36.)),
                    ))
                    .when_some(install_progress_bar(progress, p), |d, bar| {
                        d.child(div().px_3().pb_3().child(bar))
                    }),
                )
                .child(sub(
                    "You can open chat now. Manage the download in Settings → Voice & audio.",
                    p,
                ));
        }
        if self.speech.local_voice_ready() {
            return card
                .p_3()
                .gap_1()
                .child(
                    LiveRegion::new("setup-voice-ready", "Local voice is ready.")
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(sub("Choose Read aloud on a reply to hear it.", p));
        }
        let (download, disk) = match setup.voice_offer {
            Ok(size) => size,
            Err(error) => {
                return body
                    .child(LiveRegion::new("setup-voice-unavailable", error).text_color(p.danger));
            }
        };
        let action = if setup.voice_error.is_some() {
            "Retry"
        } else {
            "Install"
        };
        let install = setup_button("supertonic-install", action)
            .primary()
            .disabled(self.saving_settings)
            .on_click(cx.listener(|s, _, w, c| s.install_voice(Pack::Supertonic, w, c)));
        let size = format!(
            "{} MB download · {} MB free space required",
            download.div_ceil(1_000_000),
            disk.div_ceil(1_000_000),
        );
        body.child(card.child(setting(p, "Local voice", size, install)))
            .when_some(setup.voice_error, |d, error| {
                d.child(LiveRegion::new("setup-voice-error", error).text_color(p.danger))
            })
            .child(sub(
                "You can install this later in Settings → Voice & audio.",
                p,
            ))
    }

    fn render_ollama_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        use OllamaCheck::{Checked, Checking, Unavailable};
        let status = match setup.ollama {
            Unavailable => "Couldn’t check for Ollama",
            Checking => "Checking this computer for Ollama…",
            Checked(LocalStatus::Running) => "Ollama is running",
            Checked(LocalStatus::Installed) => "Ollama isn’t running",
            Checked(LocalStatus::NotFound) => "Ollama wasn’t found",
        };
        let running = setup.ollama == Checked(LocalStatus::Running);
        let mut body = col().gap_3().child(
            row()
                .items_center()
                .gap_3()
                .p_3()
                .rounded(px(12.))
                .bg(p.rail)
                .border_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.))
                        .rounded(px(10.))
                        .bg(if running {
                            p.success.opacity(0.14)
                        } else {
                            p.surface
                        })
                        .text_color(if running { p.success } else { p.muted })
                        .child(
                            Icon::from(if running {
                                IconName::CircleCheck
                            } else {
                                IconName::Info
                            })
                            .small(),
                        ),
                )
                .child(
                    col().gap_1().child(sub("Connection status", p)).child(
                        LiveRegion::new("setup-ollama-status", status)
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
                ),
        );
        let retry = || {
            setup_button("setup-retry-ollama", "Check again")
                .ghost()
                .on_click(cx.listener(|state, _, w, c| state.check_ollama(w, c)))
        };
        match setup.ollama {
            Checking => {}
            Unavailable => {
                body = body.child(sub("Restart Kohami to try the check again.", p));
            }
            Checked(LocalStatus::Running) => {
                if let Some(progress) = &self.model_progress {
                    body = body.child(sub(progress.clone(), p)).child(
                        row().child(
                            setup_button("setup-model-cancel", "Cancel download")
                                .ghost()
                                .on_click(cx.listener(|state, _, _, cx| {
                                    if let Some(cancel) = &state.model_install {
                                        cancel.cancel();
                                    }
                                    cx.notify();
                                })),
                        ),
                    );
                } else if self.refreshing {
                    body = body.child(sub("Finding local chat models…", p));
                } else if let Some(model) = self.current_model().or_else(|| self.models.first()) {
                    body = body.child(
                        row()
                            .items_center()
                            .gap_3()
                            .p_3()
                            .rounded(px(12.))
                            .bg(p.rail)
                            .border_1()
                            .border_color(p.line)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(40.))
                                    .rounded(px(10.))
                                    .bg(p.accent.opacity(0.14))
                                    .text_color(p.accent)
                                    .child(Icon::empty().path("icons/cpu.svg").size(px(18.))),
                            )
                            .child(
                                col().gap_1().child(sub("Active model", p)).child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(model.name.clone()),
                                ),
                            ),
                    );
                } else if self.model_error.is_some() {
                    body = body.child(sub("Couldn’t read the local models. Check that Ollama is up to date, then retry.", p)).child(row().child(retry()));
                } else {
                    body = body.child(sub("No local chat model yet. Download Qwen3 1.7B (about 1.4 GB), or choose a model later.", p))
                        .child(row().child(setup_button("setup-install-model", "Download Qwen3").outline()
                            .on_click(cx.listener(|state, _, w, c| state.open_modal(Modal::InstallModel, w, c)))));
                }
            }
            Checked(LocalStatus::Installed) => {
                body = body.child(sub(if cfg!(target_os = "linux") {
                    "Start the Ollama service or run this in a terminal, then check again:"
                } else {
                    "Open the Ollama app, then check again. You can also run this in a terminal:"
                }, p)).child(key("ollama serve", p)).child(row().child(retry()));
            }
            Checked(LocalStatus::NotFound) => {
                let (_, url, guide) = setup.target.guide();
                body = body
                    .child(row().flex_wrap().children(DownloadTarget::ALL.map(|item| {
                        let name = item.guide().0;
                        setup_button(("setup-platform", item as usize), name)
                            .ghost()
                            .selected(item == setup.target)
                            .aria_selected(item == setup.target)
                            .on_click(cx.listener(move |state, _, _, c| {
                                if let Some(setup) = state.onboarding.as_mut() {
                                    setup.target = item;
                                }
                                c.notify();
                            }))
                    })))
                    .child(sub(guide, p))
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                setup_button("setup-get-ollama", "Get Ollama")
                                    .outline()
                                    .on_click(move |_, _, c| c.open_url(url)),
                            )
                            .child(retry()),
                    );
            }
        }
        body
    }

    fn render_agent_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        let picking = self.agent_image_task.is_some();
        let name = self.agent_name.read(cx).value();
        let name_field = col()
            .flex_1()
            .min_w(px(140.))
            .gap_1()
            .child(sub("Agent name", p))
            .child(Input::new(&self.agent_name).aria_label("Agent name"))
            .when_some(setup.error.as_ref(), |field, error| {
                field.child(LiveRegion::new("setup-name-error", error.clone()).text_color(p.danger))
            });
        let picture = row()
            .gap_2()
            .child(agent_mark(
                p,
                36.,
                name.trim(),
                self.agent_avatar.as_ref().map(|image| &image.thumb),
            ))
            .child(
                setup_button(
                    "setup-choose-picture",
                    if picking {
                        "Choosing picture…"
                    } else {
                        "Choose picture"
                    },
                )
                .outline()
                .disabled(picking)
                .on_click(cx.listener(|state, _, w, c| state.choose_image(true, w, c))),
            )
            .when(self.agent_avatar.is_some(), |d| {
                d.child(
                    icon("setup-remove-picture", "icons/x.svg", "Remove picture")
                        .h(px(36.))
                        .disabled(picking)
                        .on_click(cx.listener(|state, _, _, c| {
                            state.agent_avatar = None;
                            c.notify();
                        })),
                )
            });
        col()
            .gap_3()
            .child(
                row()
                    .items_end()
                    .flex_wrap()
                    .gap_3()
                    .child(name_field)
                    .child(picture),
            )
            .child(
                col()
                    .gap_1()
                    .child(sub("Instructions (optional)", p))
                    .child(
                        Textarea::new(&self.instructions)
                            .h(px(76.))
                            .aria_label("Instructions (optional)"),
                    ),
            )
            .child(sub("You can change these later in Settings → Agent.", p))
    }
}

fn setup_button(id: impl Into<ElementId>, text: &'static str) -> Button {
    Button::new(id).label(text).h(px(36.)).px_3()
}
