use super::*;
use crate::brand::{self, Pleat};
use gpui_kit::{base::Disableable as _, component::live_region::LiveRegion};

const BLINK_DELAY: Duration = Duration::from_millis(1_600);

impl SetupStep {
    const ALL: [Self; 3] = [Self::Ollama, Self::Agent, Self::Voice];

    fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Models",
            Self::Agent => "Your agent",
            Self::Voice => "Voice",
        }
    }

    fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Ollama => ("Connect to Ollama", "Ollama runs models on this computer."),
            Self::Agent => (
                "Make it yours",
                "Your assistant is ready as Kohami. Change the name or picture if you like.",
            ),
            Self::Voice => (
                "Voice is optional",
                "Download either feature, both, or neither. They work offline after setup.",
            ),
        }
    }
}

impl DownloadTarget {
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
        let initial_portrait = self
            .agent_avatar
            .is_none()
            .then(|| random_portrait(None, &mut rand::thread_rng()));
        if let Some(index) = initial_portrait {
            self.agent_avatar = Some(portrait_attachment(index));
        }
        self.onboarding = Some(Onboarding {
            initial_portrait,
            displayed_portrait: initial_portrait,
            skip_agent: false,
            step: SetupStep::Ollama,
            chosen_model: None,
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

    fn change_setup_step(&mut self, step: SetupStep, window: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.onboarding.as_mut() else {
            return;
        };
        if setup.step == step || self.saving_settings || self.agent_image_task.is_some() {
            return;
        }
        setup.step = step;
        setup.transition += 1;
        setup.portrait_motion_at = None;
        setup.error = None;
        let transition = setup.transition;
        self.focus_onboarding(window, cx);
        self.schedule_portrait_motion(step, transition, window, cx);
        cx.notify();
    }

    fn finish_agent_step(&mut self, skip: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.onboarding.as_mut() else {
            return;
        };
        if !skip && self.agent_name.read(cx).value().trim().is_empty() {
            setup.error = Some("Enter an agent name.".into());
            self.agent_name
                .update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        setup.skip_agent = skip;
        self.change_setup_step(SetupStep::Voice, window, cx);
    }

    fn finish_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_settings || self.saving_before_close {
            return;
        }
        let (Some(setup), Some(db)) = (self.onboarding.as_mut(), self.db.clone()) else {
            return;
        };
        setup.error = None;
        let edit_agent = agent_edit(
            setup.initial_portrait,
            (!setup.skip_agent).then(|| AgentDraft {
                name: self.agent_name.read(cx).value().trim().to_owned(),
                instructions: self.instructions.read(cx).value().to_string(),
                avatar: self.agent_avatar.as_ref().map(|image| image.png.clone()),
            }),
        );
        let model = self.current_model().map(|m| m.name.clone());
        self.saving_settings = true;
        self.run(window, cx, async move {
            db.call(move |c| store::complete_onboarding(c, |s| {
                edit_agent(s);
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
                    if let Some(chosen) = setup.chosen_model
                        && state.current_model().is_none_or(|m| m.name != chosen)
                        && state.models.iter().any(|m| m.name == chosen)
                    {
                        state.select_model(chosen, w, c);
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
        let (title, intro) = if step == SetupStep::Ollama
            && self.ollama_check == OllamaCheck::Checked(LocalStatus::Running)
        {
            MODEL_COPY
        } else {
            step.copy()
        };
        let reduced = self.setup_motion_reduced(cx);
        let motion_at = if reduced || step == SetupStep::Voice {
            None
        } else {
            setup.portrait_motion_at
        };
        let expression = match step {
            SetupStep::Ollama => match self.ollama_check {
                OllamaCheck::Idle | OllamaCheck::Checking | OllamaCheck::Installing(_) => {
                    Pleat::Curious
                }
                OllamaCheck::Checked(LocalStatus::Running) => Pleat::Relieved,
                _ => Pleat::Puzzled,
            },
            SetupStep::Agent => Pleat::Focused,
            SetupStep::Voice
                if self.speech.local_voice_ready() && self.speech.dictation_ready() =>
            {
                Pleat::Relieved
            }
            SetupStep::Voice
                if self.speech.local_voice_ready() || self.speech.voice_installing() =>
            {
                Pleat::Singing
            }
            SetupStep::Voice => Pleat::Listening,
        };
        let heading = col()
            .min_w_0()
            .gap_2()
            .child(
                div()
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
            SetupStep::Ollama => self.render_ollama_setup(p, cx),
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
            SetupStep::Ollama
                if self.ollama_check != OllamaCheck::Checked(LocalStatus::Running) =>
            {
                "Set up later"
            }
            SetupStep::Ollama if self.models.is_empty() && self.downloads.active.is_none() => {
                "Choose later"
            }
            SetupStep::Ollama | SetupStep::Agent => "Continue",
            SetupStep::Voice if self.saving_settings => "Saving setup…",
            SetupStep::Voice if self.speech.voice_chosen() => "Open chat",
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
            .when(step == SetupStep::Agent, |footer| {
                footer.child(div().flex_1()).child(
                    setup_button("setup-skip-agent", "Skip")
                        .ghost()
                        .h(px(40.))
                        .disabled(blocked)
                        .on_click(
                            cx.listener(|state, _, w, c| state.finish_agent_step(true, w, c)),
                        ),
                )
            })
            .child(
                Button::new("setup-next")
                    .label(if step == SetupStep::Ollama && self.can_download() {
                        self.download_label()
                    } else {
                        action.to_owned()
                    })
                    .h(px(40.))
                    .px_4()
                    .primary()
                    .disabled(blocked)
                    .on_click(cx.listener(move |state, _, w, c| match step {
                        SetupStep::Ollama => {
                            if state.can_download() {
                                state.download_selected(w, c);
                            }
                            state.change_setup_step(SetupStep::Agent, w, c);
                        }
                        SetupStep::Agent => state.finish_agent_step(false, w, c),
                        SetupStep::Voice => state.finish_onboarding(w, c),
                    })),
            )
    }

    fn render_voice_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        let input = self.speech.dictation_installing();
        let output = self.speech.voice_installing();
        col()
            .gap_3()
            .children(self.render_dictation_install(speech::DictationSurface::Onboarding, p, cx))
            .child(self.render_spoken_replies(setup, p, cx))
            .when(input || output, |d| {
                let status = if input && output {
                    "Voice downloads run one at a time. Downloads continue in chat."
                } else {
                    "Downloads continue in chat."
                };
                d.child(sub(status, p))
            })
            .child(sub(
                "Manage downloads later in Settings → Voice & audio.",
                p,
            ))
    }

    fn render_spoken_replies(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::voice::Pack;

        let section = |action| speech::voice_section("Listen to replies", action, p);
        let status = |text: &'static str| {
            LiveRegion::new("spoken-replies-status", text)
                .text_size(px(13.))
                .text_color(p.muted)
        };
        if let Some((stage, cancel, progress)) = self.voice_install_controls(Pack::Supertonic, cx) {
            return section(Some(cancel.ghost().h(px(36.)).px_3()))
                .child(status(stage))
                .children(install_progress_bar(progress, p))
                .when_some(speech::progress_bytes(progress), |d, bytes| {
                    d.child(sub(bytes, p).text_size(px(12.)))
                });
        }
        if self.speech.local_voice_ready() {
            return section(None).child(status("Ready. Choose Read aloud on a reply to hear it."));
        }
        let (download, disk) = match setup.voice_offer {
            Ok(size) => size,
            Err(error) => return section(None).child(status(error)),
        };
        let (action, accessible) = if setup.voice_error.is_some() {
            ("Retry download", "Retry download of spoken replies")
        } else {
            ("Download spoken replies", "Download spoken replies")
        };
        let install = setup_button("supertonic-install", action)
            .accessibility_label(accessible)
            .outline()
            .disabled(self.saving_settings || self.updates.updating_voice())
            .on_click(cx.listener(|s, _, w, c| s.install_voice(Pack::Supertonic, w, c)));
        let size = format!(
            "{} download · up to {} free storage required.",
            download_size(download),
            download_size(disk),
        );
        section(Some(install))
            .child(status("Choose Read aloud on a reply to hear it."))
            .child(sub(size, p).text_size(px(12.)))
            .when_some(setup.voice_error, |d, error| {
                d.child(
                    LiveRegion::new("spoken-replies-error", error)
                        .text_size(px(13.))
                        .text_color(p.danger),
                )
            })
    }

    pub(super) fn render_ollama_setup(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use OllamaCheck::*;
        let status = match self.ollama_check {
            Checked(LocalStatus::Running) => return self.model_suggestions(p, cx),
            Idle | Checking => "Checking this computer for Ollama…",
            Checked(LocalStatus::Installed) => "Open Ollama, then check again.",
            Checked(LocalStatus::NotFound) => "Ollama wasn’t found.",
            Unavailable => "Couldn’t check for Ollama.",
            Installing(InstallStage::Downloading(..)) => "Downloading Ollama…",
            Installing(InstallStage::Verifying) => "Verifying Ollama…",
            Installing(InstallStage::Extracting) => "Unpacking Ollama…",
            Installing(InstallStage::Starting) => "Starting Ollama…",
            InstallFailed => "Couldn’t install Ollama. Check your connection and free space.",
            StartFailed => "Ollama couldn’t start. Try again or install it from the website.",
            Cancelled => "Ollama setup cancelled.",
        };
        let mut body = card(p)
            .p_4()
            .gap_3()
            .child(LiveRegion::new("ollama-status", status).font_weight(FontWeight::SEMIBOLD));
        let (_, url, guide) = DownloadTarget::current().guide();
        match self.ollama_check {
            Idle | Checking => return body,
            Installing(stage) => {
                if let InstallStage::Downloading(done, total) = stage {
                    body = body.child(sub(
                        format!(
                            "{} / {} · {}%",
                            download_size(done),
                            download_size(total),
                            done * 100 / total
                        ),
                        p,
                    ));
                }
                return body.child(
                    row().child(setup_button("cancel-ollama", "Cancel").outline().on_click(
                        cx.listener(|s, _, _, _| {
                            if let Some(token) = &s.ollama_install {
                                token.cancel();
                            }
                        }),
                    )),
                );
            }
            Checked(LocalStatus::Installed) => {
                body = body
                    .child(sub(
                        if cfg!(target_os = "linux") {
                            "Start the Ollama service or run this in a terminal:"
                        } else {
                            "You can also run this in a terminal:"
                        },
                        p,
                    ))
                    .child(key("ollama serve", p));
            }
            Checked(LocalStatus::NotFound) | InstallFailed => {
                if let Some(bundle) = install::bundle() {
                    body = body
                        .child(
                            row()
                                .flex_wrap()
                                .child(
                                    setup_button(
                                        "install-ollama",
                                        if self.ollama_check == InstallFailed {
                                            "Retry"
                                        } else {
                                            "Install here"
                                        },
                                    )
                                    .primary()
                                    .on_click(cx.listener(|s, _, w, c| s.setup_ollama(None, w, c))),
                                )
                                .child(sub(format!("About {}", download_size(bundle.bytes)), p)),
                        )
                        .child(sub("For Kohami only. No administrator access needed.", p));
                }
            }
            _ => {}
        }
        let stopped = self.ollama_check == Checked(LocalStatus::Installed);
        body.child(
            row()
                .flex_wrap()
                .when(!stopped, |r| {
                    r.child(
                        setup_button("get-ollama", "Get it from the website")
                            .outline()
                            .on_click(move |_, _, c| c.open_url(url)),
                    )
                })
                .child(
                    setup_button(
                        "check-ollama",
                        if matches!(self.ollama_check, StartFailed | Cancelled | Unavailable) {
                            "Retry"
                        } else {
                            "Check again"
                        },
                    )
                    .ghost()
                    .on_click(cx.listener(|s, _, w, c| s.check_ollama(w, c))),
                ),
        )
        .when(!stopped, |d| d.child(sub(guide, p)))
    }

    fn change_setup_picture(&mut self, shuffle: bool, cx: &mut Context<Self>) {
        let Some(setup) = self.onboarding.as_mut() else {
            return;
        };
        setup.displayed_portrait = if shuffle {
            Some(random_portrait(
                setup.displayed_portrait,
                &mut rand::thread_rng(),
            ))
        } else {
            setup.initial_portrait
        };
        self.agent_avatar = match setup.displayed_portrait {
            Some(index) => Some(portrait_attachment(index)),
            None => self
                .settings
                .as_ref()
                .and_then(|s| s.avatar_png.as_ref())
                .zip(self.avatar.as_ref())
                .map(|(png, thumb)| Attachment {
                    png: png.clone(),
                    thumb: thumb.clone(),
                }),
        };
        cx.notify();
    }

    fn render_agent_setup(&self, setup: &Onboarding, p: Palette, cx: &mut Context<Self>) -> Div {
        let picking = self.agent_image_task.is_some();
        let name = self.agent_name.read(cx).value();
        let name_field = col()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Agent name"))
            .child(Input::new(&self.agent_name).aria_label("Agent name"))
            .when_some(setup.error.as_ref(), |field, error| {
                field.child(LiveRegion::new("setup-name-error", error.clone()).text_color(p.danger))
            });
        let uploaded = setup.displayed_portrait.is_none()
            && self.agent_avatar.as_ref().is_some_and(|image| {
                self.avatar
                    .as_ref()
                    .is_none_or(|saved| !Arc::ptr_eq(saved, &image.thumb))
            });
        let picture_actions = row()
            .flex_1()
            .flex_wrap()
            .gap_2()
            .child(
                setup_button("setup-shuffle-picture", "Shuffle picture")
                    .outline()
                    .disabled(picking)
                    .on_click(cx.listener(|state, _, _, c| state.change_setup_picture(true, c))),
            )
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
            .when(uploaded, |d| {
                d.child(
                    icon("setup-remove-picture", "icons/x.svg", "Remove picture")
                        .h(px(36.))
                        .disabled(picking)
                        .on_click(
                            cx.listener(|state, _, _, c| state.change_setup_picture(false, c)),
                        ),
                )
            });
        col()
            .gap_4()
            .child(
                row()
                    .gap_3()
                    .child(agent_mark(
                        p,
                        72.,
                        name.trim(),
                        self.agent_avatar.as_ref().map(|image| &image.thumb),
                    ))
                    .child(picture_actions),
            )
            .child(name_field)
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
                    .child(Textarea::new(&self.instructions).aria_label("Instructions (optional)")),
            )
            .child(sub("You can change these later in Settings → Agent.", p))
    }
}

fn random_portrait(current: Option<usize>, rng: &mut impl rand::Rng) -> usize {
    let available = brand::AVATARS.len() - usize::from(current.is_some());
    let index = rng.gen_range(0..available);
    index + usize::from(current.is_some_and(|excluded| index >= excluded))
}

fn portrait_attachment(index: usize) -> Attachment {
    let png = brand::AVATARS[index].to_vec();
    Attachment {
        thumb: image_asset(png.clone()),
        png,
    }
}

struct AgentDraft {
    name: String,
    instructions: String,
    avatar: Option<Vec<u8>>,
}

fn agent_edit(
    initial_portrait: Option<usize>,
    draft: Option<AgentDraft>,
) -> impl FnOnce(&mut Settings) {
    move |settings| {
        if let Some(draft) = draft {
            settings.name = draft.name;
            settings.system_prompt = draft.instructions;
            settings.avatar_png = draft.avatar;
        } else if let Some(index) = initial_portrait {
            settings
                .avatar_png
                .get_or_insert_with(|| brand::AVATARS[index].to_vec());
        }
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
            .text_size(px(13.))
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
                        .text_size(px(13.))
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

#[cfg(test)]
mod agent_tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use std::prelude::v1::test;

    #[test]
    fn shuffle_offers_every_other_picture() {
        let mut rng = StdRng::seed_from_u64(17);
        for current in std::iter::once(None).chain((0..brand::AVATARS.len()).map(Some)) {
            let mut seen = [false; brand::AVATARS.len()];
            for _ in 0..128 {
                seen[random_portrait(current, &mut rng)] = true;
            }
            for (index, offered) in seen.into_iter().enumerate() {
                assert_eq!(offered, current != Some(index));
            }
        }
    }

    #[tokio::test]
    async fn skipping_or_accepting_edits_saves_the_right_profile() -> anyhow::Result<()> {
        for (skip, existing) in [(true, false), (true, true), (false, false)] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("profile.sqlite3");
            let db = Db::open_at(&path).await?;
            assert!(db.needs_onboarding());
            let initial = db
                .call(move |c| {
                    if existing {
                        store::update_settings(c, |s| {
                            s.name = "Hana".into();
                            s.system_prompt = "Use plain English.".into();
                            s.avatar_png = Some(brand::AVATARS[0].to_vec());
                        })
                    } else {
                        store::snapshot(c).map(|s| s.settings)
                    }
                })
                .await?;
            let upload = brand::AVATARS[4];
            let draft = AgentDraft {
                name: if skip { "" } else { "Finch" }.into(),
                instructions: "Use short replies.".into(),
                avatar: Some(upload.to_vec()),
            };
            let edit = agent_edit((!existing).then_some(2), (!skip).then_some(draft));
            db.call(move |c| store::complete_onboarding(c, edit))
                .await?;
            drop(db);

            let reopened = Db::open_at(path).await?;
            assert!(!reopened.needs_onboarding());
            let saved = reopened
                .call(|c| store::snapshot(c).map(|s| s.settings))
                .await?;
            if skip {
                assert_eq!(saved.name, initial.name);
                assert_eq!(saved.system_prompt, initial.system_prompt);
                let starting = initial.avatar_png.as_deref().unwrap_or(brand::AVATARS[2]);
                assert_eq!(saved.avatar_png.as_deref(), Some(starting));
            } else {
                assert_eq!(saved.name, "Finch");
                assert_eq!(saved.system_prompt, "Use short replies.");
                assert_eq!(saved.avatar_png.as_deref(), Some(upload));
            }
            assert_eq!(saved.speak_replies, initial.speak_replies);
        }
        Ok(())
    }
}
