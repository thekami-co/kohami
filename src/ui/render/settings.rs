use super::*;
use gpui_kit::base::Disableable as _;

fn choices(p: Palette) -> Div {
    row().gap_1().p_1().rounded(px(12.)).bg(p.rail).flex_wrap()
}

fn choice(id: &'static str, text: &'static str, selected: bool, p: Palette, cx: &App) -> Button {
    label(id, text)
        .custom(option_style(p.accent, cx).active(p.selected))
        .h(px(32.))
        .px_3()
        .aria_selected(selected)
        .selected(selected)
}

fn theme_preview(sample: Palette) -> Div {
    let stroke = |width, color| div().w(relative(width)).h(px(4.)).rounded_full().bg(color);
    row()
        .flex_1()
        .h_full()
        .gap_0()
        .bg(sample.canvas)
        .rounded(px(6.))
        .child(
            col()
                .w(relative(0.24))
                .h_full()
                .bg(sample.rail)
                .rounded_l(px(6.))
                .p_1()
                .gap_1()
                .justify_center()
                .child(stroke(0.75, sample.muted.opacity(0.55)))
                .child(div().h(px(8.)).rounded(px(2.)).bg(sample.selected))
                .child(stroke(0.6, sample.muted.opacity(0.35))),
        )
        .child(
            col()
                .flex_1()
                .p_2()
                .gap_1()
                .justify_center()
                .child(
                    div()
                        .ml_auto()
                        .w(relative(0.55))
                        .h(px(10.))
                        .rounded(px(4.))
                        .bg(sample.bubble),
                )
                .child(stroke(0.72, sample.ink.opacity(0.70)))
                .child(stroke(0.48, sample.muted.opacity(0.65)))
                .child(
                    row()
                        .mt_1()
                        .justify_end()
                        .bg(sample.composer)
                        .rounded(px(4.))
                        .border_1()
                        .border_color(sample.line)
                        .p(px(2.))
                        .child(div().size(px(8.)).rounded(px(3.)).bg(sample.primary)),
                ),
        )
}

impl Kohami {
    pub(super) fn render_search(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let query = self.search.read(cx).value();
        let typed = !query.trim().is_empty();
        let filter = self.filter;
        let mut results = col().gap_8();
        let mut empty = true;
        for (pin, heading_text) in [(true, "Pinned"), (false, "Recent")] {
            if (pin && matches!(filter, Filter::Recent | Filter::Memories))
                || (!pin && matches!(filter, Filter::Pinned | Filter::Memories))
            {
                continue;
            }
            let glyph = if pin {
                "icons/pin.svg"
            } else {
                "icons/message-square.svg"
            };
            let mut cards = col().gap_2();
            let mut has_cards = false;
            if typed {
                for h in self.search_hits.iter().filter(|h| {
                    self.pages
                        .iter()
                        .any(|page| page.id == h.page_id && page.pinned == pin)
                }) {
                    has_cards = true;
                    let id = h.page_id;
                    let message = h.message_id;
                    cards = cards.child(
                        search_row(
                            SharedString::from(format!("hit-{id}-{message:?}")),
                            glyph,
                            h.title.clone(),
                            if h.snippet.is_empty() {
                                None
                            } else {
                                Some(h.snippet.clone())
                            },
                            "Open",
                            p,
                        )
                        .on_click(cx.listener(move |s, _, w, c| s.show_page(id, message, w, c))),
                    );
                }
            } else {
                for page in self.pages.iter().filter(|page| page.pinned == pin) {
                    has_cards = true;
                    let id = page.id;
                    cards = cards.child(
                        search_row(
                            SharedString::from(format!("search-page-{id}")),
                            glyph,
                            page.title.clone(),
                            None,
                            "Open",
                            p,
                        )
                        .on_click(cx.listener(move |s, _, w, c| s.show_page(id, None, w, c))),
                    );
                }
            }
            if has_cards {
                empty = false;
                results = results.child(search_group(heading_text, cards, p));
            }
        }
        if matches!(filter, Filter::All | Filter::Memories) && !self.search_memories.is_empty() {
            empty = false;
            results = results.child(search_group(
                "Memories",
                col().gap_2().children(self.search_memories.iter().map(|m| {
                    search_row(
                        SharedString::from(format!("memory-result-{}", m.id)),
                        "icons/brain.svg",
                        m.text.clone(),
                        None,
                        "Settings",
                        p,
                    )
                    .on_click(cx.listener(|s, _, w, c| s.open_settings(Section::Memory, w, c)))
                })),
                p,
            ));
        }
        col()
            .size_full()
            .child(
                row()
                    .h(px(56.))
                    .flex_shrink_0()
                    .justify_between()
                    .px_5()
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        label("search-back", "Back to chat")
                            .icon(Icon::empty().path("icons/arrow-left.svg"))
                            .on_click(cx.listener(|s, _, w, c| s.back(w, c))),
                    )
                    .child(key("Esc to close", p)),
            )
            .child(
                col()
                    .id("search-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        centered(720., false)
                            .py_8()
                            .gap_4()
                            .child(
                                Input::new(&self.search)
                                    .aria_label("Search conversations and memories")
                                    .h(px(48.))
                                    .cleanable(true)
                                    .prefix(Icon::empty().path("icons/search.svg")),
                            )
                            .child(
                                choices(p).self_start().children(
                                    [
                                        (Filter::All, "All"),
                                        (Filter::Pinned, "Pinned"),
                                        (Filter::Recent, "Recent"),
                                        (Filter::Memories, "Memories"),
                                    ]
                                    .map(|(filter, text)| {
                                        choice(text, text, self.filter == filter, p, cx).on_click(
                                            cx.listener(move |s, _, _, c| {
                                                s.filter = filter;
                                                c.notify();
                                            }),
                                        )
                                    }),
                                ),
                            )
                            .when(empty, |c| {
                                c.child(sub(
                                    if typed {
                                        "No local results. Try a different search."
                                    } else {
                                        match filter {
                                            Filter::All => {
                                                "Your local chats and memories will appear here."
                                            }
                                            Filter::Pinned => "No pinned chats.",
                                            Filter::Recent => "No recent chats.",
                                            Filter::Memories => "No saved memories.",
                                        }
                                    },
                                    p,
                                ))
                            })
                            .when(!empty, |c| c.child(results.mt_6())),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_settings(
        &self,
        p: Palette,
        compact: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut nav = col()
            .w(px(if compact { 176. } else { 232. }))
            .h_full()
            .flex_shrink_0()
            .p_3()
            .gap_3()
            .bg(p.rail)
            .border_r_1()
            .border_color(p.line)
            .child(
                row()
                    .justify_between()
                    .child(
                        label("settings-back", "Back to chat")
                            .h(px(34.))
                            .track_focus(&self.settings_focus)
                            .icon(Icon::empty().path("icons/arrow-left.svg"))
                            .on_click(cx.listener(|s, _, w, c| s.back(w, c))),
                    )
                    .when(!compact, |r| r.child(key("Esc", p))),
            );
        let mut items = col()
            .id("settings-pages")
            .gap_1()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (section, title, glyph) in [
            (Section::Appearance, "Appearance", "icons/palette.svg"),
            (Section::Agent, "Agent", "icons/user.svg"),
            (Section::Models, "Models", "icons/cpu.svg"),
            (Section::Memory, "Memory", "icons/brain.svg"),
            (Section::Voice, "Voice & audio", "icons/volume-2.svg"),
            (Section::Web, "Web search", "icons/globe.svg"),
            (Section::Skills, "Skills", "icons/puzzle.svg"),
            (Section::Updates, "Updates", "icons/download.svg"),
        ] {
            let selected = section == self.section;
            items = items.child(
                menu_action(title, title, Icon::empty().path(glyph), p.accent, cx)
                    .min_h(px(if compact { 36. } else { 40. }))
                    .aria_selected(selected)
                    .selected(selected)
                    .on_click(cx.listener(move |s, _, w, c| s.section(section, w, c))),
            );
        }
        nav = nav
            .child(line(p))
            .when(!compact, |nav| nav.child(heading("Settings").px_3()))
            .child(items)
            .when(window.viewport_size().height >= px(600.), |nav| {
                nav.child(line(p))
                    .child(sub("Stored locally · No account", p).px_2())
            });
        let body = if let Some(settings) = &self.settings {
            self.settings_body(settings, p, compact, window, cx)
        } else {
            col().child(sub("Local settings are not available yet.", p))
        };
        row()
            .gap_0()
            .size_full()
            .items_start()
            .child(nav)
            .child(
                col()
                    .id("settings-scroll")
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_y_scroll()
                    .child(
                        centered(720., compact)
                            .py(px(if compact { 18. } else { 32. }))
                            .child(body),
                    ),
            )
            .into_any_element()
    }

    fn theme_picker(
        &self,
        p: Palette,
        selected: &str,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let columns = if compact { 2 } else { 3 };
        col()
            .id("theme-picker")
            .p_4()
            .gap_3()
            .child(
                col()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Theme"))
                    .child(sub(
                        "System follows your device’s light or dark appearance.",
                        p,
                    )),
            )
            .children(theme::THEMES.chunks(columns).map(|themes| {
                row().children(themes.iter().map(|&(id, name)| {
                    let sample = Palette::resolve(id, WindowAppearance::Light);
                    let checked = selected == id;
                    let preview = row()
                        .gap_0()
                        .h(px(64.))
                        .p(px(1.))
                        .rounded(px(7.))
                        .bg(sample.line)
                        .child(theme_preview(sample))
                        .when(id == "system", |d| {
                            d.child(theme_preview(Palette::resolve(id, WindowAppearance::Dark)))
                        });
                    Button::new(id)
                        .custom(option_style(p.accent, cx).active(p.accent.opacity(0.08)))
                        .small()
                        .h_auto()
                        .flex_1()
                        .min_w_0()
                        .p_2()
                        .rounded(px(14.))
                        .border_1()
                        .border_color(if checked { p.accent } else { p.line })
                        .accessibility_label(name)
                        .aria_selected(checked)
                        .selected(checked)
                        .child(
                            col().w_full().gap_2().child(preview).child(
                                row()
                                    .justify_between()
                                    .child(name)
                                    .child(selection_mark(checked, p)),
                            ),
                        )
                        .on_click(cx.listener(move |s, _, w, c| s.change_theme(id, w, c)))
                }))
            }))
    }

    pub(super) fn settings_body(
        &self,
        s: &Settings,
        p: Palette,
        compact: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match self.section {
            Section::Appearance => col().gap_4().child(heading("Appearance")).child(
                card(p)
                    .child(self.theme_picker(p, &s.theme, compact, cx))
                    .child(line(p))
                    .child(setting(p, "Font family", "Choose how text appears in Kohami.",
                        choices(p).children(theme::FONTS.map(|(id, text)| {
                            choice(id, text, s.font == id, p, cx)
                                .on_click(cx.listener(move |s, _, w, c| s.change_font(id, w, c)))
                        }))))
                    .child(line(p))
                    .child(setting(p, "Reduced motion", "Skip animations and keep the voice meter still.",
                        toggle("reduced-motion", "Reduced motion", s.reduced_motion, p)
                            .on_click(cx.listener(|s, _, w, c| s.toggle_reduced(w, c))))),
            ).child(
                card(p).p_4().gap_3()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Keyboard shortcuts"))
                    .children([("New chat","Ctrl+N"),("Search","Ctrl+F"),("Toggle history","Ctrl+B"),("Settings","Ctrl+,"),("Send / new line","Enter / Shift+Enter")].map(|(name, shortcut)| {
                        row().justify_between().child(name).child(
                            key(shortcut, p).bg(p.rail).border_1().border_color(p.line)
                                .rounded(px(6.)).px_2().py_1(),
                        )
                    })),
            ),
            Section::Agent => self.render_agent_settings(p, cx),
            Section::Models=>col().gap_4().child(heading("Models")).child(sub("Models run through Ollama at 127.0.0.1. Use OLLAMA_NO_CLOUD=1 to disable cloud features in Ollama.",p))
                .child(self.render_models(p,cx)).children(self.model_status(p,cx)),
            Section::Memory=>col().gap_4().child(row().justify_between().child(heading("Memory")).child(primary("add-memory","Add memory").icon(Icon::empty().path("icons/plus.svg")).on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::Memory(None),w,c)))))
                .child(sub("Saved memories are stored locally in kohami.memory.txt.", p))
                .child(card(p).child(setting(p,"Memory in chat","Kohami can recall saved facts and suggest new memories for you to review. Turning this off keeps saved entries.",toggle("memory-enabled","Memory in chat",s.memory_enabled,p).on_click(cx.listener(|s,_,w,c|s.toggle_memory(w,c))))))
                .child(Input::new(&self.memory_search).h(px(40.)).prefix(Icon::from(IconName::Search).small().text_color(p.accent)).aria_label("Search saved memories"))
                .when(self.memories.is_empty(),|r|r.child(sub("No matching memories.",p)))
                .child(col().gap_1().children(self.memories.iter().map(|m|{
                    let id=m.id;let rev=m.revision;
                    card(p).p_3().child(row().justify_between().child(div().flex_1().min_w_0().child(m.text.clone()))
                        .child(label(SharedString::from(format!("edit-memory-{id}")),"Edit").on_click(cx.listener(move|s,_,w,c|s.open_modal(Modal::Memory(Some((id,rev))),w,c))))
                        .child(label(SharedString::from(format!("delete-memory-{id}")),"Delete").text_color(p.danger).on_click(cx.listener(move|s,_,w,c|s.open_modal(Modal::DeleteMemory(id,rev),w,c)))))
                }))).child(row().justify_end().child(label("clear-memories","Clear all memories").text_color(p.danger).on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::ClearMemory,w,c))))),
            Section::Voice=>self.render_voice_settings(p,window,cx),
            Section::Updates => self.render_updates(s, p, cx),
            Section::Web=>col().gap_4().child(heading("Web search")).child(card(p)
                .child(setting(p,"Web search","Let models suggest searches. You can still ask for a one-time search when this is off.",toggle("web-enabled","Web search",s.web_search_enabled,p).on_click(cx.listener(|s,_,w,c|s.toggle_web(w,c)))))
                .child(line(p))
                .child(setting(
                    p,
                    "Always allow search",
                    "Send search queries without review. Follow-up searches can use recent messages to identify the topic.",
                    toggle("search-always-allow", "Always allow search", s.search_always_allow, p)
                        .disabled(!s.web_search_enabled)
                        .when(!s.web_search_enabled, |button| button.opacity(0.45))
                        .on_click(cx.listener(|s, _, w, c| {
                            s.save_settings(|s| s.search_always_allow = !s.search_always_allow, w, c);
                        })),
                ))
                .child(line(p)).child(setting(p,"Search provider","Parallel doesn’t need an API key. Changing providers turns off web search.",choices(p).children(Provider::ALL.map(|provider|{
                    choice(provider.id(),provider.label(),self.provider()==provider,p,cx).on_click(cx.listener(move|s,_,w,c|s.select_provider(provider,w,c)))
                }))))
                .when(self.provider()==Provider::Brave,|b|b.child(line(p)).child(setting(p,"Brave API key",self.brave_key.as_ref().map_or_else(||"Not set".into(),|key|format!("{}{}",key.masked(),if self.brave_key_session{" · This session"}else{""})),row().flex_wrap()
                    .child(label("brave-help","Get a key").on_click(|_,_,c|c.open_url("https://api-dashboard.search.brave.com/")))
                    .child(label("brave-set-key","Set key").on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::BraveKey,w,c))))
                    .when(self.brave_key.is_some(),|r|r.child(label("brave-remove-key","Remove").on_click(cx.listener(|s,_,w,c|s.remove_key(w,c))))))))),
            Section::Skills=>col().gap_4()
                .child(row().justify_between().child(heading("Skills"))
                    .child(label("refresh-skills","Refresh").icon(Icon::empty().path("icons/refresh-cw.svg")).on_click(cx.listener(|s,_,w,c|s.scan_skills(w,c)))))
                .child(sub("Kohami discovers local skills in ~/.agents/skills. Skills never grant permissions or run scripts.",p))
                .children(self.catalog.entries().iter().map(|e|card(p).p_4().gap_1().child(div().font_weight(FontWeight::SEMIBOLD).child(e.name.clone())).child(sub(e.description.clone(),p))))
                .children(self.catalog.issues().iter().map(|issue|sub(format!("{issue:?}"),p))),
        }
    }

    fn render_agent_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let picking = self.agent_image_task.is_some();
        col().gap_4().child(heading("Agent")).child(
            card(p)
                .p_4()
                .gap_4()
                .child(
                    row()
                        .gap_3()
                        .child(agent_mark(
                            p,
                            56.,
                            self.agent_display_name(),
                            self.agent_avatar.as_ref().map(|image| &image.thumb),
                        ))
                        .child(
                            row()
                                .flex_wrap()
                                .child(
                                    label(
                                        "choose-avatar",
                                        if picking {
                                            "Choosing image…"
                                        } else {
                                            "Choose image"
                                        },
                                    )
                                    .disabled(picking)
                                    .on_click(cx.listener(|s, _, w, c| s.choose_image(true, w, c))),
                                )
                                .when(self.agent_avatar.is_some(), |r| {
                                    r.child(
                                        label("remove-avatar", "Remove image")
                                            .disabled(picking)
                                            .on_click(cx.listener(|s, _, _, c| {
                                                s.agent_avatar = None;
                                                c.notify();
                                            })),
                                    )
                                }),
                        ),
                )
                .child(
                    col()
                        .gap_1()
                        .child(sub("Agent name", p))
                        .child(Input::new(&self.agent_name).aria_label("Agent name")),
                )
                .child(
                    col()
                        .gap_1()
                        .child(sub("Instructions for future replies", p))
                        .child(
                            Textarea::new(&self.instructions)
                                .aria_label("Instructions for future replies"),
                        ),
                )
                .child(
                    row()
                        .justify_end()
                        .child(
                            label("cancel-agent", "Cancel")
                                .on_click(cx.listener(|s, _, w, c| s.back(w, c))),
                        )
                        .child(
                            primary("save-agent", "Save agent")
                                .disabled(picking || self.saving_settings)
                                .on_click(cx.listener(|s, _, w, c| s.save_agent(w, c))),
                        ),
                ),
        )
    }

    pub(super) fn render_modal(
        &self,
        modal: &Modal,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = |id: i64| {
            self.pages
                .iter()
                .find(|page| page.id == id)
                .map_or("this chat", |p| p.title.as_str())
        };
        let (name,description,action,editor,input)=match *modal {
            Modal::Rename(id)=>("Rename chat",format!("Change the title of {}.",title(id)),"Save",true,"Chat title"),
            Modal::Delete(id)=>("Delete chat?",format!("Delete “{}”, including its messages and draft? Saved memories are separate and won’t be deleted.",title(id)),"Delete chat",false,""),
            Modal::Busy=>("Another chat is replying","You can view the active reply or stop it and send this draft.".into(),"Stop and send",false,""),
            Modal::Memory(previous)=>(if previous.is_some(){"Edit memory"}else{"Add memory"},"Saved facts can be recalled across chats on this device.".into(),"Save",true,"Memory text"),
            Modal::DeleteMemory(..)=>("Delete memory?","This fact will no longer be recalled. Existing transcripts won’t change.".into(),"Delete memory",false,""),
            Modal::ClearMemory=>("Clear all memories?","This permanently removes all saved facts. Your chats aren’t affected.".into(),"Clear memories",false,""),
            Modal::InstallModel=>("Install Qwen3 1.7B?","Ollama will download about 1.4 GB from ollama.com. Make sure it has at least 2 GB of free disk space. No message will be sent automatically.".into(),"Install",false,""),
            Modal::EnableWeb=>("Enable web search?",format!("Models with tools can suggest searches. You review each query before it’s sent to {}.",self.provider().label()),"Enable",false,""),
            Modal::BraveKey=>("Set Brave API key","Store the key in your OS keyring, or keep it only until Kohami closes. Setting a key does not turn on web search.".into(),"Save to keyring",true,"Brave API key"),
            Modal::Close=>("Discard unsent images?","Text drafts are saved, but unsent images will be lost.".into(),"Discard and close",false,""),
            Modal::InstallVoice(pack)=>self.voice_offer(pack),
        };
        let mut buttons = row().justify_end().flex_wrap().child(
            label("cancel-modal", "Cancel").on_click(cx.listener(|s, _, w, c| s.back(w, c))),
        );
        if matches!(modal, Modal::Busy) {
            buttons = buttons.child(label("busy-view-reply", "View reply").on_click(cx.listener(
                |s, _, w, c| {
                    if let Some(a) = &s.active {
                        let id = a.page;
                        s.modal = None;
                        s.show_page(id, None, w, c);
                    }
                },
            )));
        }
        if matches!(modal, Modal::BraveKey) {
            buttons = buttons.child(
                label("session-key", "Use this session")
                    .on_click(cx.listener(|s, _, w, c| s.store_key(true, w, c))),
            );
        }
        if !action.is_empty() {
            let destructive = matches!(
                modal,
                Modal::Delete(_) | Modal::DeleteMemory(..) | Modal::ClearMemory | Modal::Close
            );
            buttons = buttons.child(
                primary("confirm-modal", action)
                    .when(destructive, |b| b.danger())
                    .h(px(34.))
                    .on_click(cx.listener(|s, _, w, c| {
                        if matches!(s.modal, Some(Modal::BraveKey)) {
                            s.store_key(false, w, c);
                        } else {
                            s.confirm_modal(w, c);
                        }
                    })),
            );
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .track_focus(&self.modal_focus)
            .bg(gpui_kit::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(panel_entrance(
                card(p)
                    .w_full()
                    .max_w(px(460.))
                    .rounded(px(18.))
                    .shadow_lg()
                    .p_5()
                    .gap_4()
                    .child(heading(name))
                    .child(sub(description, p))
                    .when(editor, |d| {
                        d.child(Input::new(&self.edit).aria_label(input))
                    })
                    .child(buttons),
                (ElementId::from("dialog-entrance"), name),
            ))
            .focus_trap("kohami-dialog", &self.modal_focus)
            .into_any_element()
    }
}

fn search_group(name: &'static str, cards: Div, p: Palette) -> Div {
    col().gap_3().child(sub(name, p)).child(cards)
}

fn search_row(
    id: SharedString,
    glyph: &'static str,
    title: String,
    detail: Option<String>,
    action: &'static str,
    p: Palette,
) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .h_auto()
        .min_h(px(if detail.is_some() { 88. } else { 60. }))
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
        .px_4()
        .py_3()
        .accessibility_label(format!("{action}: {title}"))
        .child(
            row()
                .w_full()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap_4()
                        .child(
                            div().mt_0p5().flex_shrink_0().child(
                                Icon::empty()
                                    .path(glyph)
                                    .with_size(px(18.))
                                    .text_color(p.accent),
                            ),
                        )
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .child(clipped(title).font_weight(FontWeight::SEMIBOLD))
                                .when_some(detail, |r, s| {
                                    r.child(clipped(s).text_size(px(13.)).text_color(p.muted))
                                }),
                        ),
                )
                .child(
                    sub(action, p)
                        .text_color(p.accent)
                        .font_weight(FontWeight::SEMIBOLD)
                        .flex_shrink_0(),
                ),
        )
}
