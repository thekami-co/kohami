use super::*;
use gpui_kit::base::Disableable as _;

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
                                row().children(
                                    [
                                        (Filter::All, "All"),
                                        (Filter::Pinned, "Pinned"),
                                        (Filter::Recent, "Recent"),
                                        (Filter::Memories, "Memories"),
                                    ]
                                    .map(|(filter, text)| {
                                        label(text, text)
                                            .h(px(36.))
                                            .px_4()
                                            .aria_selected(self.filter == filter)
                                            .when(self.filter == filter, |b| b.bg(p.elevated))
                                            .on_click(cx.listener(move |s, _, _, c| {
                                                s.filter = filter;
                                                c.notify();
                                            }))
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
            .w(px(if compact { 155. } else { 248. }))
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
                            .track_focus(&self.settings_focus)
                            .icon(Icon::empty().path("icons/arrow-left.svg"))
                            .on_click(cx.listener(|s, _, w, c| s.back(w, c))),
                    )
                    .when(!compact, |r| r.child(key("Esc", p))),
            );
        let mut items = col().gap_1().flex_1();
        for (section, title, glyph) in [
            (Section::Appearance, "Appearance", "icons/palette.svg"),
            (Section::Agent, "Agent", "icons/user.svg"),
            (Section::Models, "Models", "icons/cpu.svg"),
            (Section::Memory, "Memory", "icons/brain.svg"),
            (Section::Voice, "Voice & audio", "icons/volume-2.svg"),
            (Section::Web, "Web search", "icons/globe.svg"),
            (Section::Skills, "Skills", "icons/plug.svg"),
            (Section::Updates, "Updates", "icons/download.svg"),
        ] {
            items = items.child(
                Button::new(title)
                    .ghost()
                    .small()
                    .accessibility_label(title)
                    .child(
                        row()
                            .w_full()
                            .child(Icon::empty().path(glyph).small())
                            .child(title),
                    )
                    .aria_selected(section == self.section)
                    .when(section == self.section, |b| b.bg(p.surface))
                    .on_click(cx.listener(move |s, _, w, c| s.section(section, w, c))),
            );
        }
        nav = nav
            .child(items)
            .child(line(p))
            .child(sub("Stored locally · No account", p));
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
                            .pt_8()
                            .pb_8()
                            .gap_6()
                            .child(col().gap_1().child(heading("Settings")).child(sub(
                                "Chat history and settings are stored on this device.",
                                p,
                            )))
                            .child(body),
                    ),
            )
            .into_any_element()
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
            Section::Appearance=>col().gap_3().child(caption("Appearance",p)).child(card(p)
                .child(setting(p,"Theme","Choose a base theme or follow your system.",row().flex_wrap().children(theme::THEMES.map(|(id,text)|
                    label(id,text).aria_selected(s.theme==id).when(s.theme==id,|b|b.bg(p.elevated)).on_click(cx.listener(move|s,_,w,c|s.change_theme(id,w,c)))))))
                .child(line(p)).child(setting(p,"Font family","Use your platform font or choose a bundled typeface.",row().flex_wrap().children(theme::FONTS.map(|(id,text)|
                    label(id,text).aria_selected(s.font==id).when(s.font==id,|b|b.bg(p.elevated)).on_click(cx.listener(move|s,_,w,c|s.change_font(id,w,c)))))))
                .child(line(p)).child(setting(p,"Reduced motion","Skip animations and show a static call indicator.",label("reduced-motion",if s.reduced_motion{"On"}else{"Off"}).toggled(s.reduced_motion).on_click(cx.listener(|s,_,w,c|s.toggle_reduced(w,c))))))
                .child(card(p).p_4().gap_2().child(caption("Keyboard shortcuts",p)).children([("New chat","Ctrl+N"),("Search","Ctrl+F"),("Toggle history","Ctrl+B"),("Settings","Ctrl+,"),("Send / new line","Enter / Shift+Enter")].map(|(name,shortcut)|row().justify_between().child(name).child(key(shortcut,p))))),
            Section::Agent => self.render_agent_settings(p, cx),
            Section::Models=>col().gap_3().child(caption("Models",p)).child(sub("Models run through Ollama at 127.0.0.1. Use OLLAMA_NO_CLOUD=1 to disable cloud features in Ollama.",p))
                .child(self.render_models(p,compact,cx)).children(self.model_status(p,cx)),
            Section::Memory=>col().gap_3().child(row().justify_between().child(caption("Memory",p)).child(primary("add-memory","Add memory").on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::Memory(None),w,c)))))
                .child(sub("Saved memories are stored locally in kohami.memory.txt.", p))
                .child(card(p).child(setting(p,"Memory in chat","Kohami can recall saved facts and suggest new memories for you to review. Turning this off keeps saved entries.",label("memory-enabled",if s.memory_enabled{"On"}else{"Off"}).toggled(s.memory_enabled).on_click(cx.listener(|s,_,w,c|s.toggle_memory(w,c))))))
                .child(Input::new(&self.memory_search).aria_label("Search saved memories"))
                .when(self.memories.is_empty(),|r|r.child(sub("No matching memories.",p)))
                .child(col().gap_1().children(self.memories.iter().map(|m|{
                    let id=m.id;let rev=m.revision;
                    card(p).p_3().child(row().justify_between().child(div().flex_1().min_w_0().child(m.text.clone()))
                        .child(label(SharedString::from(format!("edit-memory-{id}")),"Edit").on_click(cx.listener(move|s,_,w,c|s.open_modal(Modal::Memory(Some((id,rev))),w,c))))
                        .child(label(SharedString::from(format!("delete-memory-{id}")),"Delete").text_color(p.danger).on_click(cx.listener(move|s,_,w,c|s.open_modal(Modal::DeleteMemory(id,rev),w,c)))))
                }))).child(row().justify_end().child(label("clear-memories","Clear all memories").text_color(p.danger).on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::ClearMemory,w,c))))),
            Section::Voice=>self.render_voice_settings(p,window,cx),
            Section::Updates => self.render_updates(s, p, cx),
            Section::Web=>col().gap_3().child(caption("Web search",p)).child(card(p)
                .child(setting(p,"Web search","Let models suggest searches. You can still ask for a one-time search when this is off.",label("web-enabled",if s.web_search_enabled{"On"}else{"Off"}).toggled(s.web_search_enabled).on_click(cx.listener(|s,_,w,c|s.toggle_web(w,c)))))
                .child(line(p))
                .child(setting(
                    p,
                    "Always allow search",
                    "Send search queries without review. Follow-up searches can use recent messages to identify the topic.",
                    label("search-always-allow", if s.search_always_allow { "On" } else { "Off" })
                        .toggled(s.search_always_allow)
                        .disabled(!s.web_search_enabled)
                        .on_click(cx.listener(|s, _, w, c| {
                            s.save_settings(|s| s.search_always_allow = !s.search_always_allow, w, c);
                        })),
                ))
                .child(line(p)).child(setting(p,"Search provider","Parallel doesn’t need an API key. Changing providers turns off web search.",row().flex_wrap().children(Provider::ALL.map(|provider|{
                    let selected=self.provider()==provider;
                    label(provider.id(),provider.label()).aria_selected(selected).when(selected,|b|b.bg(p.elevated)).on_click(cx.listener(move|s,_,w,c|s.select_provider(provider,w,c)))
                }))))
                .when(self.provider()==Provider::Brave,|b|b.child(line(p)).child(setting(p,"Brave API key",self.brave_key.as_ref().map_or_else(||"Not set".into(),|key|format!("{}{}",key.masked(),if self.brave_key_session{" · This session"}else{""})),row().flex_wrap()
                    .child(label("brave-help","Get a key").on_click(|_,_,c|c.open_url("https://api-dashboard.search.brave.com/")))
                    .child(label("brave-set-key","Set key").on_click(cx.listener(|s,_,w,c|s.open_modal(Modal::BraveKey,w,c))))
                    .when(self.brave_key.is_some(),|r|r.child(label("brave-remove-key","Remove").on_click(cx.listener(|s,_,w,c|s.remove_key(w,c))))))))),
            Section::Skills=>col().gap_3().child(caption("Skills",p)).child(sub("Kohami discovers local skills in ~/.agents/skills. Skills never grant permissions or run scripts.",p))
                .child(row().child(label("refresh-skills","Refresh").on_click(cx.listener(|s,_,w,c|s.scan_skills(w,c)))))
                .children(self.catalog.entries().iter().map(|e|card(p).p_3().child(div().font_weight(FontWeight::SEMIBOLD).child(e.name.clone())).child(sub(e.description.clone(),p))))
                .children(self.catalog.issues().iter().map(|issue|sub(format!("{issue:?}"),p))),
        }
    }

    fn render_agent_settings(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let picking = self.agent_image_task.is_some();
        col().gap_3().child(caption("Agent", p)).child(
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
            buttons = buttons.child(primary("confirm-modal", action).on_click(cx.listener(
                |s, _, w, c| {
                    if matches!(s.modal, Some(Modal::BraveKey)) {
                        s.store_key(false, w, c);
                    } else {
                        s.confirm_modal(w, c);
                    }
                },
            )));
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
                            div()
                                .mt_0p5()
                                .flex_shrink_0()
                                .child(Icon::empty().path(glyph).small().text_color(p.muted)),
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
