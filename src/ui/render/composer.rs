use super::*;
use gpui_kit::{
    base::{Disableable as _, motion},
    component::live_region::LiveRegion,
};
use speech::DictationStatus;

impl Kohami {
    pub(super) fn render_composer(
        &self,
        view: &ChatView,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let owner = self.page;
        let generating = self.active.as_ref().is_some_and(|a| a.page == owner);
        let weak = cx.weak_entity();
        let call = self.speech.call_active();
        let waiting = self.current_model().is_none() && self.downloads.active.is_some();
        let queue = waiting && view.plain_draft();
        let dictation = self.speech.dictation_status();
        let cannot_see =
            !view.attachments.is_empty() && self.current_model().is_some_and(|m| !m.vision);
        let mut editor = card(p)
            .rounded(px(16.))
            .bg(p.composer)
            .p(px(14.))
            .gap(px(10.));
        if !view.attachments.is_empty() {
            let previews = view.attachments.iter().enumerate().map(|(i, a)| {
                let remove = icon(
                    SharedString::from(format!("remove-image-{i}")),
                    "icons/x.svg",
                    "Remove attachment",
                )
                .on_click(cx.listener(move |s, _, _, c| {
                    if let Some(v) = s.chats.get_mut(&owner)
                        && i < v.attachments.len()
                    {
                        v.attachments.remove(i);
                    }
                    c.notify();
                }));
                card(p).px_2().py_1().child(
                    row()
                        .child(
                            img(a.thumb.clone())
                                .size(px(32.))
                                .object_fit(ObjectFit::Cover)
                                .rounded(px(4.)),
                        )
                        .child(remove),
                )
            });
            editor = editor.child(row().flex_wrap().children(previews));
        }
        if self.queued_message.is_some() {
            editor = editor.child(
                row()
                    .justify_between()
                    .child(LiveRegion::new(
                        "queued-message",
                        "Queued · Sends when a model is ready",
                    ))
                    .child(
                        label("cancel-queued", "Cancel").on_click(cx.listener(|s, _, _, c| {
                            s.queued_message = None;
                            c.notify();
                        })),
                    ),
            );
        } else if waiting {
            editor = editor.child(sub(
                if queue {
                    "Press Enter to send automatically when the first model is ready."
                } else {
                    "Press Send when a compatible model is ready."
                },
                p,
            ));
        }
        if cannot_see {
            editor = editor.child(
                sub(
                    "This model doesn’t support images. Choose a vision model or remove the image.",
                    p,
                )
                .text_color(p.attention),
            );
        }
        if view.folder.is_some() || view.skill.is_some() {
            editor = editor.child(
                row()
                    .flex_wrap()
                    .when_some(view.folder.as_ref(), |r, folder| {
                        r.child(
                            label(
                                "remove-folder",
                                format!("Folder: {} · Remove", folder.path().display()),
                            )
                            .on_click(cx.listener(
                                move |s, _, _, c| {
                                    if let Some(v) = s.chats.get_mut(&owner)
                                        && let Some(f) = v.folder.take()
                                    {
                                        f.revoke();
                                    }
                                    c.notify();
                                },
                            )),
                        )
                    })
                    .when_some(view.skill.as_ref(), |r, skill| {
                        r.child(
                            label("remove-skill", format!("Skill: {skill} · Remove")).on_click(
                                cx.listener(move |s, _, _, c| {
                                    if let Some(v) = s.chats.get_mut(&owner) {
                                        v.skill = None;
                                    }
                                    c.notify();
                                }),
                            ),
                        )
                    }),
            );
        }
        editor
            .child(
                Textarea::new(&self.composer)
                    .appearance(false)
                    .bordered(false)
                    .aria_label("Message")
                    .text_size(px(CHAT_TEXT_SIZE))
                    .on_paste(move |item, w, c| {
                        let Some(image) = item.entries().iter().find_map(|e| match e {
                            ClipboardEntry::Image(i) => Some(i),
                            _ => None,
                        }) else {
                            return false;
                        };
                        let _ = weak.update(c, |s, c| s.pasted_image(image.bytes.clone(), w, c));
                        true
                    }),
            )
            .when_some(dictation, |editor, status| {
                let (meter, message) = match status {
                    DictationStatus::Starting => (None, "Starting voice input · Esc to cancel"),
                    DictationStatus::Recording(meter) => (
                        Some(meter.clone()),
                        "Dictating · Stop to insert text, Esc to discard",
                    ),
                    DictationStatus::Transcribing => (None, "Transcribing…"),
                };
                editor.child(
                    row().min_h(px(24.)).children(meter).child(
                        LiveRegion::new("dictation-status", message)
                            .text_size(px(13.))
                            .text_color(p.muted),
                    ),
                )
            })
            .child(
                row()
                    .justify_between()
                    .child(self.render_add(view, p, window, cx))
                    .child(row().gap_1().when(!call, |r| {
                        let mic = match dictation {
                            None => icon("dictate", "icons/mic.svg", "Voice dictation"),
                            Some(DictationStatus::Starting) => {
                                icon("dictate", "icons/x.svg", "Cancel voice input")
                            }
                            Some(DictationStatus::Recording(_)) => {
                                icon("dictate", "icons/square.svg", "Stop dictation").primary()
                            }
                            Some(DictationStatus::Transcribing) => {
                                icon("dictate", "icons/loader-circle.svg", "Transcribing")
                                    .loading(!cx.reduce_motion())
                                    .disabled(true)
                            }
                        };
                        r.child(
                            mic.size(px(32.))
                                .on_click(cx.listener(|s, _, w, c| s.toggle_dictation(w, c))),
                        )
                        .child(
                            icon("call", "icons/phone.svg", "Start voice call")
                                .size(px(32.))
                                .disabled(dictation.is_some())
                                .on_click(cx.listener(|s, _, w, c| s.start_call(w, c))),
                        )
                        .child(if generating {
                            icon("stop-reply", "icons/square.svg", "Stop reply")
                                .primary()
                                .w(px(32.))
                                .h(px(32.))
                                .on_click(cx.listener(|s, _, w, c| {
                                    s.stop_turn();
                                    s.focus_composer(w, c);
                                    c.notify();
                                }))
                        } else {
                            icon(
                                "send-message",
                                "icons/arrow-up.svg",
                                if queue { "Queue message" } else { "Send" },
                            )
                            .primary()
                            .w(px(32.))
                            .h(px(32.))
                            .disabled(
                                view.draft.trim().is_empty() && view.attachments.is_empty()
                                    || cannot_see
                                    || self.queued_message.is_some()
                                    || (waiting && !queue),
                            )
                            .on_click(cx.listener(|s, _, w, c| {
                                s.focus_composer(w, c);
                                s.submit(w, c);
                            }))
                        })
                    })),
            )
            .children(self.render_dictation_install(speech::DictationSurface::Composer, p, cx))
            .when(call, |e| e.child(self.render_call(p, cx)))
    }

    fn render_add(
        &self,
        view: &ChatView,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Popover {
        let open = matches!(self.panel, Panel::Add | Panel::Skills);
        let angle = motion::transition(
            "composer-plus",
            if open {
                std::f32::consts::FRAC_PI_4
            } else {
                0.
            },
            motion::Transition::new(Duration::from_millis(160)),
            window,
            cx,
        );
        let label = if open {
            "Close tools"
        } else {
            "Add attachments or tools"
        };
        let weak = cx.weak_entity();
        dropdown(
            "composer-tools",
            Anchor::BottomLeft,
            if self.panel == Panel::Skills {
                320.
            } else {
                240.
            },
            p,
        )
        .open(open)
        .on_open_change(move |open, _, cx| {
            let _ = weak.update(cx, |s, cx| {
                if *open {
                    s.panel = Panel::Add;
                } else if matches!(s.panel, Panel::Add | Panel::Skills) {
                    s.panel = Panel::None;
                }
                cx.notify();
            });
        })
        .trigger(
            Button::new("add")
                .ghost()
                .small()
                .size(px(32.))
                .aria_expanded(open)
                .accessibility_label(label)
                .tooltip(label)
                .child(
                    Icon::empty()
                        .path("icons/plus.svg")
                        .with_size(px(18.))
                        .rotate(radians(angle)),
                ),
        )
        .when(open, |popover| {
            if self.panel == Panel::Skills {
                popover.child(self.render_skill_picker(view, p, cx))
            } else {
                popover.child(self.render_tool_actions(view, p, cx))
            }
        })
    }

    pub(super) fn open_skill_picker(
        &mut self,
        panel: Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel = panel;
        self.scan_skills(window, cx);
        self.skill_query
            .update(cx, |i, c| i.set_value("", window, c));
        let query = self.skill_query.clone();
        window.defer(cx, move |w, c| query.update(c, |i, c| i.focus(w, c)));
        cx.notify();
    }

    fn render_tool_actions(&self, view: &ChatView, p: Palette, cx: &mut Context<Self>) -> Div {
        let web = self.settings.as_ref().is_some_and(|s| s.web_search_enabled);
        let folder_label = if view.folder.is_some() {
            "Change folder"
        } else {
            "Attach folder"
        };
        let folder_help = if self.current_model().is_some_and(|m| !m.tools) {
            "Choose a model with tool support to use files from your folder."
        } else {
            "Folder access is limited to this chat. You approve every change."
        };
        let action = |id, text, glyph: &'static str| {
            menu_action(id, text, Icon::empty().path(glyph), p.accent, cx)
        };
        col()
            .gap_1()
            .child(
                action("web-toggle", "Web search", "icons/globe.svg")
                    .toggled(web)
                    .selected(web)
                    .child(ToggleTrack {
                        checked: web,
                        palette: p,
                    })
                    .on_click(cx.listener(|s, _, w, c| s.toggle_web(w, c))),
            )
            .child(div().px_3().py_1().child(line(p)))
            .child(
                action("attach-image", "Attach image", "icons/image.svg")
                    .on_click(cx.listener(|s, _, w, c| s.choose_image(false, w, c))),
            )
            .child(
                action("choose-folder", folder_label, "icons/folder-open.svg")
                    .tooltip(folder_help)
                    .on_click(cx.listener(|s, _, w, c| s.choose_folder(w, c))),
            )
            .child(
                action("use-skill", "Use skill", "icons/puzzle.svg")
                    .child(
                        Icon::empty()
                            .path("icons/chevron-right.svg")
                            .small()
                            .text_color(p.muted),
                    )
                    .track_focus(&self.skill_picker_focus)
                    .on_click(cx.listener(|s, _, w, c| s.open_skill_picker(Panel::Skills, w, c))),
            )
    }

    pub(super) fn render_skill_picker(
        &self,
        view: &ChatView,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let query = self.skill_query.read(cx).value().trim().to_lowercase();
        let entries = self.catalog.entries();
        let mut matches = entries
            .iter()
            .filter(|e| {
                query.is_empty()
                    || e.name.to_lowercase().contains(&query)
                    || e.description.to_lowercase().contains(&query)
            })
            .peekable();
        let owner = self.page;
        let results = if matches.peek().is_none() {
            sub(
                if entries.is_empty() {
                    "No local skills found in ~/.agents/skills."
                } else {
                    "No skills match your search."
                },
                p,
            )
            .p_2()
            .into_any_element()
        } else {
            col()
                .id("skill-results")
                .max_h(px(184.))
                .overflow_y_scroll()
                .gap_1()
                .children(matches.map(|entry| {
                    let name = entry.name.clone();
                    let selected = view.skill.as_deref() == Some(name.as_str());
                    menu_row(SharedString::from(name.clone()), p.accent, cx)
                        .accessibility_label(name.clone())
                        .aria_selected(selected)
                        .selected(selected)
                        .child(
                            row()
                                .w_full()
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .gap_1()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_color(p.muted)
                                                .text_size(px(12.))
                                                .child(entry.description.clone()),
                                        ),
                                )
                                .child(selection_mark(selected, p)),
                        )
                        .on_click(cx.listener(move |s, _, w, c| {
                            if let Some(v) = s.chats.get_mut(&owner) {
                                s.queued_message = None;
                                v.skill = Some(name.clone());
                            }
                            s.panel = Panel::None;
                            s.focus_composer(w, c);
                            c.notify();
                        }))
                }))
                .into_any_element()
        };
        col()
            .gap_2()
            .child(
                row()
                    .justify_between()
                    .child(caption("Local skills", p))
                    .when(self.panel == Panel::Skills, |r| {
                        r.child(
                            label("back-tools", "Back")
                                .icon(Icon::empty().path("icons/arrow-left.svg"))
                                .on_click(cx.listener(|s, _, w, c| {
                                    s.switch_panel(Panel::Add, c);
                                    let focus = s.skill_picker_focus.clone();
                                    w.defer(c, move |w, c| focus.focus(w, c));
                                })),
                        )
                    }),
            )
            .child(
                Input::new(&self.skill_query)
                    .h(px(40.))
                    .prefix(Icon::from(IconName::Search).small().text_color(p.accent))
                    .aria_label("Find a local skill"),
            )
            .child(results)
    }
}
