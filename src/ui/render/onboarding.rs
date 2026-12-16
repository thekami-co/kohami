use super::*;
use crate::brand::{self, Pleat};
use gpui_kit::{base::Disableable as _, component::live_region::LiveRegion};

const BLINK_DELAY: Duration = Duration::from_millis(1_600);

impl SetupStep {
    const ALL: [Self; 3] = [Self::Ollama, Self::Agent, Self::Voice];

    fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Local model",
            Self::Agent => "Your agent",
            Self::Voice => "Voice",
        }
    }

    fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Ollama => (
                "Connect to Ollama",
                "Ollama runs the model behind your chats on this computer.",
            ),
            Self::Agent => (
                "Name your agent",
                "Choose a name. A picture and instructions are optional.",
            ),
            Self::Voice => (
                "Listen to replies",
                "Install offline voice to read replies aloud. No GPU needed.",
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
            portrait_motion_at: None,
            error: None,
        });
        self.focus_onboarding(window, cx);
        self.schedule_portrait_motion(SetupStep::Ollama, 0, window, cx);
        self.check_ollama(window, cx);
    }

    fn schedule_portrait_motion(
        &self,
        step: SetupStep,
        transition: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if step == SetupStep::Voice || self.setup_motion_reduced(cx) {
            return;
        }
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(BLINK_DELAY).await;
            let _ = weak.update(cx, |state, cx| {
                if let Some(setup) = state.onboarding.as_mut()
                    && setup.transition == transition
                {
                    setup.portrait_motion_at = Some(Instant::now());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn setup_motion_reduced(&self, cx: &App) -> bool {
        cx.reduce_motion() || self.settings.as_ref().is_some_and(|s| s.reduced_motion)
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
            setup.portrait_motion_at = None;
            setup.error = None;
            let transition = setup.transition;
            self.focus_onboarding(window, cx);
            self.schedule_portrait_motion(step, transition, window, cx);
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
        let viewport = window.viewport_size();
        let split = viewport.width >= px(900.) && viewport.height >= px(560.);
        let content_inset = if split {
            ((viewport.height - px(480.)) * 0.28).min(px(80.))
        } else {
            px(12.)
        };
        let step = setup.step;
        let (title, intro) = step.copy();
        let reduced = self.setup_motion_reduced(cx);
        let motion_at = if reduced {
            None
        } else {
            setup.portrait_motion_at
        };
        let expression = match step {
            SetupStep::Ollama => match setup.ollama {
                OllamaCheck::Checking | OllamaCheck::Checked(LocalStatus::Running) => {
                    Pleat::Curious
                }
                _ => Pleat::Puzzled,
            },
            SetupStep::Agent => Pleat::Focused,
            SetupStep::Voice => Pleat::Singing,
        };
        let heading = col()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .font_family("Inter")
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(if split { 40. } else { 30. }))
                    .line_height(px(if split { 48. } else { 36. }))
                    .child(title),
            )
            .child(
                sub(intro, p)
                    .max_w(px(440.))
                    .text_size(px(15.))
                    .line_height(px(22.)),
            );
        let heading = if reduced {
            heading.into_any_element()
        } else {
            panel_entrance(heading, ("setup-heading", setup.transition)).into_any_element()
        };
        let controls = match step {
            SetupStep::Ollama => self.render_ollama_setup(setup, p, cx),
            SetupStep::Agent => self.render_agent_setup(setup, p, cx),
            SetupStep::Voice => self.render_voice_setup(setup, p, cx),
        };
        let main = col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .max_w(px(560.))
            .mx_auto()
            .py(px(if split { 20. } else { 0. }))
            .child(setup_progress(step, p))
            .child(
                col()
                    .id(("setup-scroll", setup.transition))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_1()
                    .child(
                        col()
                            .flex_shrink_0()
                            .pt(content_inset)
                            .pb_3()
                            .gap(px(if split { 24. } else { 12. }))
                            .child(
                                row()
                                    .justify_between()
                                    .gap_4()
                                    .child(heading)
                                    .when(!split, |d| {
                                        d.child(pleat_card(expression, motion_at, false, p))
                                    }),
                            )
                            .child(controls)
                            .when(step == SetupStep::Voice, |d| {
                                d.children(setup.error.as_ref().map(|e| {
                                    LiveRegion::new("setup-error", e.clone()).text_color(p.danger)
                                }))
                            }),
                    ),
            )
            .child(self.setup_footer(setup, p, cx));
        div()
            .track_focus(&setup.focus)
            .flex()
            .size_full()
            .max_w(px(1180.))
            .mx_auto()
            .gap(px(56.))
            .px(px(if split { 40. } else { 24. }))
            .py(px(if split { 32. } else { 16. }))
            .when(split, |d| {
                d.child(pleat_card(expression, motion_at, true, p))
            })
            .child(main)
            .into_any_element()
    }

    fn setup_footer(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        let step = setup.step;
        let action = match step {
            SetupStep::Ollama if self.models.is_empty() => "Continue without a model",
            SetupStep::Ollama | SetupStep::Agent => "Continue",
            SetupStep::Voice if self.saving_settings => "Saving setup…",
            SetupStep::Voice
                if self.speech.local_voice_ready() || self.speech.voice_installing() =>
            {
                "Open chat"
            }
            SetupStep::Voice => "Skip to chat",
        };
        let blocked = self.saving_settings || self.agent_image_task.is_some();
        row()
            .flex_shrink_0()
            .justify_between()
            .gap_3()
            .mx_1()
            .border_t_1()
            .border_color(p.line)
            .pt_3()
            .child(match step {
                SetupStep::Ollama => div().into_any_element(),
                SetupStep::Agent | SetupStep::Voice => setup_button("setup-back", "Back")
                    .ghost()
                    .h(px(40.))
                    .disabled(blocked)
                    .on_click(cx.listener(move |state, _, w, c| {
                        let previous = if step == SetupStep::Agent {
                            SetupStep::Ollama
                        } else {
                            SetupStep::Agent
                        };
                        state.change_setup_step(previous, w, c);
                    }))
                    .into_any_element(),
            })
            .child(
                setup_button("setup-next", action)
                    .h(px(40.))
                    .px_4()
                    .primary()
                    .disabled(
                        blocked
                            || (step == SetupStep::Ollama && setup.ollama == OllamaCheck::Checking),
                    )
                    .on_click(cx.listener(move |state, _, w, c| match step {
                        SetupStep::Ollama => state.change_setup_step(SetupStep::Agent, w, c),
                        SetupStep::Agent => state.change_setup_step(SetupStep::Voice, w, c),
                        SetupStep::Voice => state.finish_onboarding(w, c),
                    })),
            )
    }

    fn render_voice_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::voice::Pack;

        let card = card(p);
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
                return card
                    .p_3()
                    .child(LiveRegion::new("setup-voice-unavailable", error).text_color(p.muted));
            }
        };
        let action = if setup.voice_error.is_some() {
            "Retry"
        } else {
            "Install"
        };
        let install = setup_button("supertonic-install", action)
            .outline()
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
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Agent name"))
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
            .gap_4()
            .child(
                row()
                    .items_start()
                    .flex_wrap()
                    .gap_3()
                    .child(name_field)
                    .child(picture.mt(px(24.))),
            )
            .child(
                col()
                    .gap_1()
                    .child(
                        row()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Instructions"),
                            )
                            .child(sub("Optional", p)),
                    )
                    .child(
                        Textarea::new(&self.instructions)
                            .h(px(76.))
                            .aria_label("Instructions (optional)"),
                    ),
            )
            .child(sub("You can change these later in Settings → Agent.", p))
    }
}

fn setup_progress(step: SetupStep, p: Palette) -> Div {
    let index = step as usize + 1;
    col()
        .flex_shrink_0()
        .mx_1()
        .gap_2()
        .child(
            LiveRegion::new(
                "setup-step",
                format!("Step {index} of {}", SetupStep::ALL.len()),
            )
            .text_size(px(12.))
            .text_color(p.muted),
        )
        .child(row().gap_3().children(SetupStep::ALL.map(|item| {
            let current = item == step;
            let done = (item as usize) < step as usize;
            col()
                .flex_1()
                .gap_2()
                .child(div().h(px(3.)).rounded_full().bg(if current {
                    p.accent
                } else if done {
                    p.accent.opacity(0.45)
                } else {
                    p.line
                }))
                .child(
                    row()
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(if current { p.ink } else { p.muted })
                        .font_weight(if current {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(item.label())
                        .when(done, |d| {
                            d.child(Icon::empty().path("icons/check.svg").size(px(12.)))
                        }),
                )
        })))
}

fn pleat_card(expression: Pleat, motion_at: Option<Instant>, large: bool, p: Palette) -> Div {
    let (top, bottom, orbit): (Hsla, Hsla, Hsla) = if p.dark {
        (
            rgb(0x473361).into(),
            rgb(0x2d2242).into(),
            rgb(0xd6baff).into(),
        )
    } else {
        (
            rgb(0xf6eaff).into(),
            rgb(0xddd0f4).into(),
            rgb(0x634a97).into(),
        )
    };
    let frame = col()
        .relative()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(linear_gradient(
            155.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 1.),
        ));
    if !large {
        return frame
            .size(px(80.))
            .rounded(px(16.))
            .items_center()
            .justify_center()
            .child(brand::portrait(expression, 64., motion_at));
    }

    let ring = |edge: f32, opacity| {
        div()
            .absolute()
            .top(px((320. - edge) / 2.))
            .left(px((320. - edge) / 2.))
            .size(px(edge))
            .rounded_full()
            .border_1()
            .border_color(orbit.opacity(opacity))
    };
    let dot = |x, y, edge, color: Hsla| {
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .size(px(edge))
            .rounded_full()
            .bg(color)
    };
    frame.w(px(360.)).rounded(px(24.)).child(
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .child(
                div()
                    .relative()
                    .flex()
                    .size(px(320.))
                    .items_center()
                    .justify_center()
                    .child(ring(310., 0.16))
                    .child(ring(258., 0.22))
                    .child(dot(253., 47., 8., rgb(0xfab387).into()))
                    .child(dot(30., 208., 6., orbit))
                    .child(dot(274., 243., 5., orbit.opacity(0.58)))
                    .child(brand::portrait(expression, 218., motion_at)),
            ),
    )
}

fn setup_button(id: impl Into<ElementId>, text: &'static str) -> Button {
    Button::new(id).label(text).h(px(36.)).px_3()
}
