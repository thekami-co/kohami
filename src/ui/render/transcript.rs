use super::*;

impl Kohami {
    pub(super) fn message_row(
        &mut self,
        page: i64,
        index: usize,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mark = self.mark(p, 32.);
        let copy_owner = cx.weak_entity();
        let agent = self.agent_display_name().to_owned();
        let Some(view) = self.chats.get_mut(&page) else {
            return div().into_any_element();
        };
        let Some(record) = view.rows.get_mut(index) else {
            return div().into_any_element();
        };
        let m = &record.message;
        let id = m.id;
        let user = m.role == "user";
        let empty = m.content.is_empty();
        let status = m.status.clone();
        let call = m.origin == "call";
        let mut content = col()
            .min_w_0()
            .gap_2()
            .text_size(px(CHAT_TEXT_SIZE))
            .line_height(relative(1.55))
            .when(call, |r| r.italic());
        if user {
            content = content
                .max_w(relative(0.8))
                .rounded(px(16.))
                .bg(p.bubble)
                .when(p.pleat, |c| {
                    c.relative()
                        .rounded_tr(px(0.))
                        .child(paper_corner(p.canvas, rgb(theme::LILAC).into()))
                })
                .px_4()
                .py_3();
        } else {
            let name = clipped(agent)
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(14.));
            let generating = self.active.as_ref().filter(|a| {
                m.role == "assistant"
                    && !call
                    && !empty
                    && status == "pending"
                    && page == self.page
                    && a.page == page
                    && a.answer == Some(id)
                    && a.approval.is_none()
                    && !a.cancel.is_cancelled()
            });
            content = if let Some(active) = generating {
                let reduced =
                    cx.reduce_motion() || self.settings.as_ref().is_some_and(|s| s.reduced_motion);
                content.child(row().child(name).child(generating_badge(
                    id,
                    active.first_text_at,
                    reduced,
                    p,
                )))
            } else {
                content.child(name)
            };
        }
        if !empty {
            let state = record.markdown.get_or_insert_with(|| {
                cx.new(|c| TextViewState::markdown(&m.content, c).selectable(true))
            });
            content = content.child(
                TextView::new(state)
                    .selectable(true)
                    .stream_fade(false)
                    .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                    .on_link_click(|url, _, _, cx| {
                        if url.starts_with("https://") || url.starts_with("http://") {
                            cx.open_url(url.as_ref());
                        }
                    })
                    .style(
                        TextViewStyle::default()
                            .inline_code(HighlightStyle {
                                color: Some(p.ink),
                                background_color: Some(p.elevated),
                                ..Default::default()
                            })
                            .code_block(
                                StyleRefinement::default()
                                    .pt(px(40.))
                                    .text_size(px(14.))
                                    .not_italic()
                                    .font_family(theme::CODE_FONT),
                            ),
                    )
                    .inline_code_style(
                        StyleRefinement::default()
                            .text_size(px(14.))
                            .not_italic()
                            .font_family(theme::CODE_FONT),
                    )
                    .code_block_actions(move |block, _, _| {
                        let copy_owner = copy_owner.clone();
                        let code = block.code();
                        let span = block.span;
                        label("copy-code", "Copy code").on_click(move |_, _, cx| {
                            let source = copy_owner
                                .upgrade()
                                .and_then(|owner| {
                                    let message = &owner
                                        .read(cx)
                                        .chats
                                        .get(&page)?
                                        .rows
                                        .iter()
                                        .find(|r| r.message.id == id)?
                                        .message;
                                    let span = span?;
                                    fenced_body(message.content.get(span.start..span.end)?)
                                        .map(str::to_owned)
                                })
                                .unwrap_or_else(|| code.to_string());
                            cx.write_to_clipboard(ClipboardItem::new_string(source));
                        })
                    }),
            );
        }
        let mut thumb_load = false;
        if m.has_images {
            match &record.thumbs {
                Some(images) => {
                    content =
                        content.child(row().flex_wrap().children(images.iter().map(|img_data| {
                            img(img_data.clone())
                                .h(px(92.))
                                .max_w(px(150.))
                                .object_fit(ObjectFit::Contain)
                                .rounded(px(8.))
                        })))
                }
                None => {
                    record.thumbs = Some(Vec::new());
                    thumb_load = true;
                }
            }
        }
        let mut actions = row().gap_1().not_italic();
        if !user {
            if status == "pending" && empty {
                content = content.child(sub("Thinking…", p));
            } else if status == "interrupted" {
                content = content.child(sub("Stopped", p).text_color(p.attention));
            } else if status == "failed" {
                content = content.child(sub("Reply failed", p).text_color(p.danger));
            }
            if status == "complete" && !empty {
                let text = m.content.clone();
                actions = actions.child(
                    icon(
                        SharedString::from(format!("speak-{id}")),
                        "icons/volume-2.svg",
                        if self.speech.playing(id) {
                            "Stop audio"
                        } else {
                            "Read aloud"
                        },
                    )
                    .size(px(28.))
                    .on_click(cx.listener(move |s, _, w, c| s.read_aloud(id, text.clone(), w, c))),
                );
            }
            if !empty {
                let text = m.content.clone();
                actions = actions.child(
                    icon(
                        SharedString::from(format!("copy-{id}")),
                        "icons/copy.svg",
                        "Copy reply",
                    )
                    .size(px(28.))
                    .on_click(move |_, _, c| {
                        c.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                    }),
                );
            }
            if view.unsaved.contains_key(&id) {
                actions = actions.child(
                    label("retry-save", "Retry save")
                        .on_click(cx.listener(move |s, _, w, c| s.retry_save(id, w, c))),
                );
            } else if matches!(status.as_str(), "failed" | "interrupted")
                && index + 1 == view.rows.len()
            {
                actions = actions.child(label("retry-reply", "Retry").on_click(cx.listener(
                    move |s, _, w, c| {
                        if s.active.is_none() {
                            s.start_turn(String::new(), "typed", None, Some(id), None, w, c);
                        }
                    },
                )));
            }
            if let Some(sources) = view.sources.get(&id) {
                actions = actions.child(
                    label("sources", format!("Sources · {}", sources.len())).on_click(cx.listener(
                        move |s, _, _, c| {
                            if let Some(v) = s.chats.get_mut(&page) {
                                if !v.expanded.remove(&id) {
                                    v.expanded.insert(id);
                                }
                                v.list.remeasure_items(index..index + 1);
                            }
                            c.notify();
                        },
                    )),
                );
                if view.expanded.contains(&id) {
                    content = content.child(card(p).p_2().children(
                        sources.iter().enumerate().map(|(i, source)| {
                            let url = source.url.to_string();
                            label(
                                SharedString::from(format!("source-{i}")),
                                source.title.clone(),
                            )
                            .on_click(move |_, _, c| c.open_url(&url))
                        }),
                    ));
                }
            }
        }
        let has_gap = view.gap_after == Some(id);
        if thumb_load {
            self.load_thumbs(page, id, window, cx);
        }
        let message = if user {
            col().items_end().child(content)
        } else {
            row().items_start().child(mark).child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(content)
                    .child(actions),
            )
        };
        col()
            .w_full()
            .when(has_gap, |r| {
                r.child(
                    label("bridge-history", "Load next messages")
                        .on_click(cx.listener(|s, _, w, c| s.bridge_history(w, c))),
                )
            })
            .when(index == 0, |r| r.pt_8())
            .pb(px(28.))
            .child(message)
            .into_any_element()
    }

    pub(super) fn render_approval(
        &self,
        pending: &Pending,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut content = card(p)
            .gap_2()
            .p_3()
            .border_color(p.attention.opacity(0.56));
        let (yes, no) = match &pending.detail {
            chat::Decision::Search { provider, query } => {
                let details = if query.trim().is_empty() {
                    format!(
                        "Enter what to search for. Only this query is sent to {}.",
                        provider.label()
                    )
                } else {
                    format!("Only the query below is sent to {}.", provider.label())
                };
                content = content
                    .child(caption("Review web search", p))
                    .child(sub(details, p))
                    .child(Textarea::new(&self.decision_input).aria_label("Search query"));
                ("Search", "Continue without search")
            }
            chat::Decision::File(review) => {
                content = content
                    .child(caption("Review file change", p))
                    .child(sub(format!("{} · {:?}", review.path, review.kind), p))
                    .child(
                        col()
                            .id("review-diff")
                            .max_h(px(155.))
                            .overflow_y_scroll()
                            .bg(p.rail)
                            .rounded(px(8.))
                            .p_2()
                            .font_family(theme::CODE_FONT)
                            .text_size(px(14.))
                            .children(review.diff.lines().map(|l| {
                                div()
                                    .text_color(if l.starts_with('+') {
                                        p.success
                                    } else if l.starts_with('-') {
                                        p.danger
                                    } else {
                                        p.muted
                                    })
                                    .child(l.to_owned())
                            })),
                    );
                ("Approve once", "Reject")
            }
            chat::Decision::Memory { current, proposed } => {
                content = content
                    .child(caption(
                        if current.is_some() {
                            "Review memory change"
                        } else {
                            "Remember this?"
                        },
                        p,
                    ))
                    .when_some(current.as_ref(), |r, t| {
                        r.child(sub(format!("Current: {t}"), p))
                    })
                    .when(proposed.is_some(), |r| {
                        r.child(Textarea::new(&self.decision_input).aria_label("Proposed memory"))
                    });
                (
                    if proposed.is_some() { "Save" } else { "Forget" },
                    "Dismiss",
                )
            }
        };
        content.child(
            row()
                .justify_end()
                .child(label("deny", no).on_click(cx.listener(|s, _, _, c| s.decide(false, c))))
                .child(
                    primary("approve", yes).on_click(cx.listener(|s, _, _, c| s.decide(true, c))),
                ),
        )
    }
}

fn generating_badge(id: i64, first_text_at: Option<Instant>, reduced: bool, p: Palette) -> Div {
    const FADE: Duration = Duration::from_millis(100);

    let dot = div().size(px(6.)).rounded_full().bg(p.accent);
    let badge = row().flex_none();
    let badge = match first_text_at {
        Some(start) if !reduced && start.elapsed() < FADE => {
            let ease = ease_out_quint();
            badge.child(dot.with_animation(
                ("generating-dot", id as u64),
                // GPUI drives the frames; the turn's timestamp also survives a row remount.
                Animation::new(FADE).with_easing(move |_| {
                    ease(start.elapsed().min(FADE).as_secs_f32() / FADE.as_secs_f32())
                }),
                |dot, t| dot.opacity(0.45 + 0.55 * t),
            ))
        }
        _ => badge.child(dot),
    };
    badge.child(sub("Generating…", p).text_color(p.ink))
}

fn fenced_body(source: &str) -> Option<&str> {
    let (opening, body) = source.split_once('\n')?;
    let opening = opening.trim_start_matches([' ', '\t']);
    let marker = opening
        .as_bytes()
        .first()
        .copied()
        .filter(|b| matches!(b, b'`' | b'~'))?;
    let width = opening.bytes().take_while(|&b| b == marker).count();
    if width < 3 {
        return None;
    }
    // Markdown's parsed code normalizes line endings and drops the final line break.
    for (offset, line) in body.split_inclusive('\n').scan(0, |offset, line| {
        let start = *offset;
        *offset += line.len();
        Some((start, line))
    }) {
        let line = line.trim_end_matches(['\r', '\n', ' ', '\t']);
        let fence = line.trim_start_matches(' ');
        if line.len() - fence.len() > 3 {
            continue;
        }
        let marks = fence.bytes().take_while(|&b| b == marker).count();
        if marks >= width && fence[marks..].is_empty() {
            return Some(&body[..offset]);
        }
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::fenced_body;

    #[test]
    fn copies_fenced_body_without_normalizing_its_bytes() {
        assert_eq!(
            fenced_body("```rust\r\nfn main() {\r\n}\r\n```"),
            Some("fn main() {\r\n}\r\n")
        );
        assert_eq!(
            fenced_body("~~~~text\n~~~\n  日本 \n~~~~"),
            Some("~~~\n  日本 \n")
        );
        assert_eq!(fenced_body("```\nunfinished"), Some("unfinished"));
        assert_eq!(fenced_body("```\n    ```\n```"), Some("    ```\n"));
        assert_eq!(fenced_body("    indented"), None);
    }
}
