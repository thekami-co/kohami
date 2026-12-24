mod composer;
mod onboarding;
mod settings;
mod transcript;
mod updates;

use super::*;
use gpui_kit::base::{Disableable as _, FocusTrapElement as _, Selectable as _, motion};
use gpui_kit::component::{
    Icon, IconName, Sizable, Theme, TitleBar,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    input::{Input, Textarea},
    popover::Popover,
    text::{TextView, TextViewStyle},
};
use gpui_kit::prelude::FluentBuilder as _;

const MODEL_COPY: (&str, &str) = (
    "Choose your models",
    "Pick one or more. You can keep chatting while they download.",
);
const CHAT_WIDTH: f32 = 720.;
const CHAT_TEXT_SIZE: f32 = 16.;

struct RailResize;

fn clamp_rail_width(width: Pixels, viewport: Pixels) -> Pixels {
    let min = px(192.);
    let max = (viewport - px(480.)).clamp(min, px(400.));
    width.clamp(min, max)
}

fn label(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    Button::new(id).label(text).ghost().small()
}
fn icon(id: impl Into<ElementId>, glyph: &'static str, text: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::empty().path(glyph))
        .accessibility_label(text)
        .tooltip(text)
}
fn dropdown(id: impl Into<ElementId>, anchor: Anchor, width: f32, p: Palette) -> Popover {
    Popover::new(id)
        .anchor(anchor)
        .offset(px(8.))
        .w(px(width))
        .p_3()
        .bg(p.elevated)
        .rounded(px(18.))
        .shadow_lg()
        .border_1()
        .border_color(p.ink.opacity(0.10))
}

fn option_style(accent: Hsla, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .hover(accent.opacity(0.10))
        .active(accent.opacity(0.18))
}

fn menu_row(id: impl Into<ElementId>, accent: Hsla, cx: &App) -> Button {
    Button::new(id)
        .custom(option_style(accent, cx))
        .small()
        .rounded(px(10.))
        .h_auto()
        .min_h(px(40.))
        .px_3()
        .py_2()
        .w_full()
        .justify_start()
}

fn menu_action(id: &'static str, text: &'static str, icon: Icon, accent: Hsla, cx: &App) -> Button {
    menu_row(id, accent, cx).accessibility_label(text).child(
        row()
            .flex_1()
            .text_size(px(14.))
            .child(icon.with_size(px(18.)).text_color(accent))
            .child(text),
    )
}

fn selection_mark(selected: bool, p: Palette) -> Div {
    div().w(px(16.)).flex_shrink_0().when(selected, |slot| {
        slot.child(Icon::from(IconName::Check).small().text_color(p.accent))
    })
}

// A single button owns focus, its accessible name, and the toggled state.
#[derive(IntoElement)]
struct ToggleTrack {
    checked: bool,
    palette: Palette,
}

impl RenderOnce for ToggleTrack {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let thumb = motion::transition(
            "toggle-thumb",
            if self.checked { px(16.) } else { px(0.) },
            motion::Transition::new(Duration::from_millis(160)),
            window,
            cx,
        );
        div()
            .relative()
            .w(px(36.))
            .h(px(20.))
            .flex_shrink_0()
            .rounded_full()
            .bg(if self.checked {
                p.primary
            } else {
                p.muted.opacity(0.24)
            })
            .when(self.checked, |track| {
                track.child(
                    div().absolute().left(px(3.)).top(px(4.)).child(
                        Icon::from(IconName::Check)
                            .with_size(px(12.))
                            .text_color(p.on_primary),
                    ),
                )
            })
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(3.) + thumb)
                    .size(px(14.))
                    .rounded_full()
                    .bg(if self.checked { p.on_primary } else { p.ink }),
            )
    }
}

pub(super) fn toggle(id: &'static str, title: &'static str, checked: bool, p: Palette) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .w(px(48.))
        .h(px(32.))
        .px_1()
        .accessibility_label(title)
        .toggled(checked)
        .child(ToggleTrack {
            checked,
            palette: p,
        })
}

fn primary(id: &'static str, text: &'static str) -> Button {
    Button::new(id).label(text).primary().small()
}
fn line(p: Palette) -> Div {
    div().w_full().h(px(1.)).bg(p.line)
}
fn row() -> Div {
    div().flex().items_center().gap_2()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn panel_entrance(panel: Div, id: impl Into<ElementId>) -> impl IntoElement {
    panel.with_animation(
        id,
        Animation::new(Duration::from_millis(220)).with_easing(ease_out_cubic),
        |panel, t| {
            panel
                .relative()
                .top(px(8. * (1. - t)))
                .opacity(0.8 + 0.2 * t)
        },
    )
}

pub(super) fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
fn sub(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(px(13.))
        .text_color(p.muted)
        .child(text.into())
}
fn caption(text: &'static str, p: Palette) -> Div {
    div()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.muted)
        .child(text)
}
fn centered(max: f32, compact: bool) -> Div {
    col()
        .w_full()
        .max_w(px(max))
        .mx_auto()
        .px(px(if compact { 16. } else { 20. }))
}
fn chat_lane(compact: bool) -> Div {
    let gutter = if compact { 16. } else { 24. };
    centered(CHAT_WIDTH + 2. * gutter, compact).px(px(gutter))
}
fn paper_corner(backdrop: Hsla, fold: Hsla) -> Div {
    div()
        .absolute()
        .top_0()
        .right_0()
        .size(px(14.))
        .rounded_bl(px(4.))
        .bg(linear_gradient(
            45.,
            linear_color_stop(fold, 0.48),
            linear_color_stop(backdrop, 0.52),
        ))
}

fn card(p: Palette) -> Div {
    col()
        .rounded(px(12.))
        .bg(p.surface)
        .border_1()
        .border_color(p.line)
}
fn key(text: &'static str, p: Palette) -> Div {
    div()
        .font_family(theme::CODE_FONT)
        .text_size(px(12.))
        .text_color(p.muted)
        .child(text)
}
fn clipped(text: impl Into<SharedString>) -> Div {
    div().truncate().min_w_0().child(text.into())
}

impl Render for Kohami {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette(window);
        let viewport = window.viewport_size().width;
        let compact = viewport < px(820.);
        let content = if let Some(setup) = &self.onboarding {
            self.render_onboarding(setup, p, window, cx)
        } else {
            match self.surface {
                Surface::Chat => self.render_chat(p, compact, window, cx),
                Surface::Search => self.render_search(p, cx),
                Surface::Settings => self.render_settings(p, compact, window, cx),
            }
        };
        let weak = cx.weak_entity();
        col()
            .id("kohami")
            .key_context("Kohami")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.canvas)
            .text_color(p.ink)
            .font_family(Theme::global(cx).font_family.clone())
            .text_size(px(14.))
            .line_height(rems(1.45))
            .on_action(cx.listener(|s, _: &NewChat, w, c| {
                if s.modal.is_none() && s.onboarding.is_none() {
                    s.new_chat(w, c)
                }
            }))
            .on_action(cx.listener(|s, _: &HistorySearch, w, c| {
                if s.modal.is_none() && s.onboarding.is_none() {
                    s.open_search(w, c)
                }
            }))
            .on_action(cx.listener(|s, _: &OpenSettings, w, c| {
                if s.modal.is_none() && s.onboarding.is_none() {
                    s.open_settings(Section::Appearance, w, c)
                }
            }))
            .on_action(cx.listener(|s, _: &ToggleHistory, w, c| {
                if s.modal.is_none() && s.onboarding.is_none() {
                    s.toggle_history(w, c)
                }
            }))
            .on_action(cx.listener(|s, _: &GoBack, w, c| {
                if s.onboarding.is_none() || s.modal.is_some() {
                    s.back(w, c);
                }
            }))
            .child(
                TitleBar::new()
                    .on_close_window(move |_, window, cx| {
                        let _ = weak.update(cx, |state, cx| state.request_close(window, cx));
                    })
                    .child(
                        row()
                            .h_full()
                            .child(crate::brand::icon(20.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Kohami")),
                    ),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(content))
            .children(
                self.modal
                    .as_ref()
                    .map(|modal| self.render_modal(modal, p, cx)),
            )
    }
}

fn agent_mark(p: Palette, size: f32, name: &str, avatar: Option<&Arc<gpui_kit::Image>>) -> Div {
    let radius = px(size * 0.25);
    let mark = div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .flex_shrink_0()
        .rounded(radius)
        .bg(p.accent.opacity(0.14))
        .text_color(p.accent)
        .font_weight(FontWeight::SEMIBOLD);
    if let Some(image) = avatar {
        mark.child(
            img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Cover)
                .rounded(radius),
        )
    } else if name == "Kohami" {
        mark.child(crate::brand::icon(size))
    } else {
        mark.child(
            name.chars()
                .next()
                .unwrap_or('K')
                .to_uppercase()
                .to_string(),
        )
    }
}

impl Kohami {
    fn agent_display_name(&self) -> &str {
        self.settings.as_ref().map_or("Kohami", |s| s.name.as_str())
    }

    fn mark(&self, p: Palette, size: f32) -> Div {
        agent_mark(p, size, self.agent_display_name(), self.avatar.as_ref())
    }

    fn render_chat(
        &self,
        p: Palette,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_rail = self.history_open(compact);
        let title = self
            .pages
            .iter()
            .find(|page| page.id == self.page)
            .map_or("New chat", |page| page.title.as_str());
        let model = self.current_model();
        let model_text = model.map_or("Choose model", |m| m.name.as_str());
        let loading = self.db.is_none() && self.db_error.is_none();
        let view = self.chats.get(&self.page);
        let mut main = col()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(
                row()
                    .h(px(56.))
                    .flex_shrink_0()
                    .justify_between()
                    .px(px(if compact { 16. } else { 24. }))
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        row()
                            .min_w_0()
                            .child(
                                icon(
                                    "toggle-history",
                                    "icons/panel-left.svg",
                                    if show_rail {
                                        "Hide chat history"
                                    } else {
                                        "Show chat history"
                                    },
                                )
                                .size(px(32.))
                                .aria_expanded(show_rail)
                                .on_click(cx.listener(|s, _, w, c| s.toggle_history(w, c))),
                            )
                            .child(
                                clipped(title.to_owned())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(15.))
                                    // Center the visible text against the icon, not the line box.
                                    .relative()
                                    .bottom(px(1.)),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .child({
                                let open = self.panel == Panel::Models;
                                let weak = cx.weak_entity();
                                dropdown("model-picker", Anchor::TopRight, 360., p)
                                    .open(open)
                                    .track_focus(&self.model_query.read(cx).focus_handle(cx))
                                    .on_open_change(move |open, window, cx| {
                                        let _ = weak.update(cx, |s, cx| {
                                            if *open {
                                                s.panel = Panel::Models;
                                                s.model_query.update(cx, |input, cx| {
                                                    input.set_value("", window, cx);
                                                });
                                            } else if s.panel == Panel::Models {
                                                s.panel = Panel::None;
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .trigger(
                                        Button::new("model-picker-trigger")
                                            .ghost()
                                            .small()
                                            .h(px(32.))
                                            .px_3()
                                            .accessibility_label(format!("Model: {model_text}"))
                                            .aria_expanded(open)
                                            .child(
                                                row()
                                                    .gap_2()
                                                    .child(div().size(px(6.)).rounded_full().bg(
                                                        if model.is_some() {
                                                            p.accent
                                                        } else {
                                                            p.attention
                                                        },
                                                    ))
                                                    .child(
                                                        clipped(model_text.to_owned())
                                                            .max_w(px(if compact {
                                                                126.
                                                            } else {
                                                                175.
                                                            }))
                                                            .text_size(px(12.)),
                                                    )
                                                    .child(
                                                        Icon::from(if open {
                                                            IconName::ChevronUp
                                                        } else {
                                                            IconName::ChevronDown
                                                        })
                                                        .small()
                                                        .text_color(p.muted),
                                                    ),
                                            ),
                                    )
                                    .when(open, |menu| {
                                        menu.child(self.render_model_dropdown(p, cx))
                                    })
                            })
                            .child(self.chat_options(self.page, Panel::ChatOptions, p, cx)),
                    ),
            )
            .children(self.update_notice(p, cx))
            .when_some(
                self.active.as_ref().filter(|a| a.page != self.page),
                |main, a| {
                    let id = a.page;
                    let name = self
                        .pages
                        .iter()
                        .find(|p| p.id == id)
                        .map(|p| p.title.as_str())
                        .unwrap_or("Another chat");
                    main.child(
                        row()
                            .justify_between()
                            .px_5()
                            .py_2()
                            .bg(p.surface)
                            .border_b_1()
                            .border_color(p.line)
                            .child(
                                row()
                                    .min_w_0()
                                    .child(div().size(px(7.)).rounded_full().bg(p.attention))
                                    .child(clipped(format!(
                                        "{name} · {}",
                                        if a.approval.is_some() {
                                            "Decision needed"
                                        } else {
                                            "Replying in background"
                                        }
                                    ))),
                            )
                            .child(label("view-background", "View reply").on_click(
                                cx.listener(move |s, _, w, c| s.show_page(id, None, w, c)),
                            )),
                    )
                },
            );
        if loading || self.loading_page {
            main = main.child(
                col()
                    .flex_1()
                    .justify_center()
                    .items_center()
                    .child(sub("Opening chat…", p)),
            );
        } else if let Some(error) = &self.db_error {
            main = main.child(
                col().flex_1().justify_center().child(
                    centered(600., compact)
                        .gap_3()
                        .child(heading("Couldn’t open local data"))
                        .child(sub(error.clone(), p))
                        .child(
                            row().child(
                                primary("retry-db", "Retry")
                                    .on_click(cx.listener(|s, _, w, c| s.open_store(w, c))),
                            ),
                        ),
                ),
            );
        } else if view.is_some_and(|v| !v.rows.is_empty()) {
            let view = view.expect("checked above");
            let list_state = view.list.clone();
            let weak = cx.weak_entity();
            let page = self.page;
            main = main
                .when(view.older, |m| {
                    m.child(
                        div().flex().justify_center().pt_1().child(
                            label(
                                "older",
                                if view.loading_older {
                                    "Loading…"
                                } else {
                                    "Load earlier messages"
                                },
                            )
                            .on_click(cx.listener(|s, _, w, c| s.load_older(w, c))),
                        ),
                    )
                })
                .child(
                    chat_lane(compact).flex_1().min_h_0().child(
                        list(list_state, move |index, window, app| {
                            weak.update(app, |s, c| s.message_row(page, index, p, window, c))
                                .unwrap_or_else(|_| div().into_any_element())
                        })
                        .w_full()
                        .flex_1()
                        .min_h_0(),
                    ),
                )
                .when(!view.list.is_following_tail(), |m| {
                    m.child(div().flex().justify_center().child(
                        label("jump-latest", "Jump to latest").on_click(cx.listener(
                            |s, _, _, c| {
                                if let Some(v) = s.chats.get(&s.page) {
                                    v.list.set_follow_mode(FollowMode::Tail);
                                    v.list.scroll_to_end();
                                }
                                c.notify();
                            },
                        )),
                    ))
                });
        } else {
            let height = window.viewport_size().height;
            let short = p.pleat && height < px(560.);
            let mascot_size = if short {
                52.
            } else if height < px(560.) {
                72.
            } else if p.pleat {
                120.
            } else {
                104.
            };
            let mascot = div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .when(p.pleat, |d| {
                    d.child(crate::brand::paper_planes(mascot_size))
                })
                .child(
                    div()
                        .when(p.pleat, |d| d.absolute())
                        .child(crate::brand::welcome(self.page, p.dark, mascot_size)),
                );
            main = main.child(
                col()
                    .flex_1()
                    .min_h_0()
                    .justify_center()
                    .items_center()
                    .child(
                        centered(460., compact)
                            .items_center()
                            .gap(if short { px(4.) } else { px(12.) })
                            .child(mascot)
                            .child(heading("Start a conversation"))
                            .child(
                                sub(
                                    "Type a message, then press Enter to send. Your conversations stay on this device.",
                                    p,
                                )
                                .text_center(),
                            ),
                    ),
            );
        }
        if let Some(view) = view {
            main = main.child(
                chat_lane(compact)
                    .relative()
                    .pb_6()
                    .pt_2()
                    .gap_2()
                    .when_some(view.note.as_ref(), |c, n| c.child(sub(n.clone(), p)))
                    .when_some(
                        self.active
                            .as_ref()
                            .filter(|r| r.page == self.page)
                            .and_then(|a| a.activities.last()),
                        |c, n| c.child(sub(n.clone(), p)),
                    )
                    .when_some(
                        self.active
                            .as_ref()
                            .filter(|a| a.page == self.page)
                            .and_then(|a| a.approval.as_ref()),
                        |c, a| c.child(self.render_approval(a, p, cx)),
                    )
                    .when_some(self.model_status(p, cx), |c, status| c.child(status))
                    .child(self.render_composer(view, p, window, cx)),
            );
        }
        let progress = self.rail_motion.and_then(|motion| {
            if cx.reduce_motion() || self.settings.as_ref().is_some_and(|s| s.reduced_motion) {
                return None;
            }
            motion.progress(compact, show_rail, Instant::now())
        });
        if progress.is_some() {
            window.request_animation_frame();
        }
        let mut layout = div().relative().flex().size_full().min_w_0();
        if !show_rail && progress.is_none() {
            return layout.child(main).into_any_element();
        }

        let width = if compact {
            DEFAULT_RAIL_WIDTH
        } else {
            clamp_rail_width(self.rail_width, window.viewport_size().width)
        };
        let rail = self.render_rail(width, p, cx);
        // Clip a full-width rail so its contents slide without reflowing.
        let rail = if let Some(progress) = progress {
            div()
                .relative()
                .w(width * progress)
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .child(rail.absolute().right_0().top_0())
                .into_any_element()
        } else {
            rail.into_any_element()
        };
        if compact {
            layout =
                layout.child(main).child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .bg(gpui_kit::black().opacity(0.42 * progress.unwrap_or(1.)))
                        .child(rail)
                        .child(div().id("rail-dismiss").size_full().on_click(
                            cx.listener(|s, _, _, c| s.set_history_open(true, false, c)),
                        )),
                );
        } else {
            // Let the chat follow the clipped edge instead of jumping at either endpoint.
            layout = layout.child(rail).child(main);
            if progress.is_none() {
                layout = layout.child(self.render_rail_divider(width, p, cx));
            }
        }
        layout.into_any_element()
    }

    fn render_rail_divider(
        &self,
        width: Pixels,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        div()
            .id("chat-rail-divider")
            .absolute()
            .top_0()
            .bottom_0()
            .left(width - px(4.))
            .w(px(8.))
            .block_mouse_except_scroll()
            .cursor_col_resize()
            .hover(|style| style.bg(p.accent.opacity(0.25)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, event: &MouseDownEvent, _, _| {
                    s.rail_grab_offset = width - event.position.x;
                }),
            )
            .on_drag(RailResize, move |_, _, window, cx| {
                let _ = weak.update(cx, |s, cx| {
                    s.resize_rail(window.mouse_position().x, window, cx);
                });
                cx.new(|_| Empty)
            })
            .on_drag_move(
                cx.listener(|s, event: &DragMoveEvent<RailResize>, window, cx| {
                    s.resize_rail(event.event.position.x, window, cx);
                }),
            )
    }

    fn resize_rail(&mut self, pointer: Pixels, window: &Window, cx: &mut Context<Self>) {
        let width = clamp_rail_width(
            pointer + self.rail_grab_offset,
            window.viewport_size().width,
        );
        if width != self.rail_width {
            self.rail_width = width;
            cx.notify();
        }
    }

    fn render_rail(&self, width: Pixels, p: Palette, cx: &mut Context<Self>) -> Div {
        let rail = col()
            .w(width)
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(p.line)
            .bg(p.rail)
            .p_3()
            .gap_3()
            .child(
                row()
                    .h(px(40.))
                    .justify_between()
                    .px_1()
                    .child(
                        clipped(self.agent_display_name().to_owned())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        row()
                            .gap(px(2.))
                            .flex_shrink_0()
                            .child(
                                icon("search-chats", "icons/search.svg", "Search chats · Ctrl+K")
                                    .size(px(32.))
                                    .on_click(cx.listener(|s, _, w, c| s.open_search(w, c))),
                            )
                            .child(
                                icon("new-chat", "icons/square-pen.svg", "New chat · Ctrl+N")
                                    .size(px(32.))
                                    .on_click(cx.listener(|s, _, w, c| s.new_chat(w, c))),
                            ),
                    ),
            );
        let mut history = col()
            .id("history")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3();
        for (pinned, section) in [(true, "PINNED"), (false, "RECENT")] {
            let pages = self.pages.iter().filter(|page| page.pinned == pinned);
            if pinned && pages.clone().next().is_none() {
                continue;
            }
            let mut group = col().gap_1().child(caption(section, p).px_2().py_1());
            for page in pages {
                let id = page.id;
                let active = self.active.as_ref().is_some_and(|a| a.page == id);
                let unread = self.unread.contains(&id);
                let draft = self.chats.get(&id).map_or(page.has_draft, |v| {
                    !v.draft.is_empty() || !v.attachments.is_empty()
                });
                group = group.child(
                    row()
                        .justify_between()
                        .rounded(px(8.))
                        .gap_0()
                        .px_1()
                        .border_1()
                        .border_color(gpui_kit::transparent_black())
                        .when(id != self.page, |t| t.hover(|t| t.bg(p.surface)))
                        .when(id == self.page, |t| {
                            let t = t.bg(p.selected);
                            if p.pleat {
                                t.relative().rounded_tr(px(0.)).child(
                                    paper_corner(p.rail, rgb(theme::LIME).into())
                                        .top(px(-1.))
                                        .right(px(-1.)),
                                )
                            } else {
                                t.border_color(p.line)
                            }
                        })
                        .child(
                            Button::new(SharedString::from(format!("page-{id}")))
                                .custom(ButtonCustomVariant::new(cx))
                                .small()
                                .h(px(38.))
                                .flex_1()
                                .min_w_0()
                                .justify_start()
                                .aria_selected(id == self.page)
                                .accessibility_label(format!(
                                    "{}{}{}",
                                    page.title,
                                    if active {
                                        ", replying"
                                    } else if unread {
                                        ", new reply"
                                    } else {
                                        ""
                                    },
                                    if draft { ", draft" } else { "" }
                                ))
                                .child(
                                    row()
                                        .w_full()
                                        .min_w_0()
                                        .when(active || unread, |r| {
                                            r.child(
                                                div()
                                                    .size(px(7.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(if active {
                                                        p.attention
                                                    } else {
                                                        p.accent
                                                    }),
                                            )
                                        })
                                        .child(clipped(page.title.clone()).text_size(px(13.))),
                                )
                                .on_click(
                                    cx.listener(move |s, _, w, c| s.show_page(id, None, w, c)),
                                ),
                        )
                        .when(draft && id != self.page, |r| {
                            r.child(key("Draft", p).mr_1())
                        })
                        .child(self.chat_options(id, Panel::Page(id), p, cx)),
                );
            }
            history = history.child(group);
        }
        rail.child(history).child(line(p)).child(
            row()
                .w_full()
                .justify_between()
                .child(
                    label("settings", "Settings")
                        .icon(Icon::empty().path("icons/settings.svg"))
                        .on_click(
                            cx.listener(|s, _, w, c| s.open_settings(Section::Appearance, w, c)),
                        ),
                )
                .child(key("Ctrl+,", p).px_2()),
        )
    }

    fn chat_options(&self, id: i64, panel: Panel, p: Palette, cx: &mut Context<Self>) -> Popover {
        let open = self.panel == panel;
        let weak = cx.weak_entity();
        let menu_id: ElementId = if panel == Panel::ChatOptions {
            "chat-options".into()
        } else {
            SharedString::from(format!("options-{id}")).into()
        };
        dropdown(menu_id, Anchor::TopRight, 240., p)
            .open(open)
            .on_open_change(move |open, _, cx| {
                let _ = weak.update(cx, |s, cx| {
                    if *open {
                        s.panel = panel;
                    } else if s.panel == panel {
                        s.panel = Panel::None;
                    }
                    cx.notify();
                });
            })
            .trigger(
                Button::new("chat-options-trigger")
                    .when_else(
                        panel == Panel::ChatOptions,
                        |b| b.ghost(),
                        |b| b.custom(ButtonCustomVariant::new(cx).hover_foreground(p.accent)),
                    )
                    .small()
                    .size(px(32.))
                    .icon(Icon::from(IconName::Ellipsis).when(
                        panel == Panel::ChatOptions,
                        // Match the sidebar glyph's 20-unit ink width; the ellipsis spans 18.
                        |icon| icon.transform(Transformation::scale(size(20. / 18., 1.))),
                    ))
                    .accessibility_label("Chat options")
                    .aria_expanded(open),
            )
            .when(open, |menu| {
                let pinned = self.pages.iter().any(|page| page.id == id && page.pinned);
                use gpui_kit::assets::IconName as Glyph;
                let action =
                    |id, text, glyph: Glyph| menu_action(id, text, Icon::from(glyph), p.accent, cx);
                menu.child(
                    col()
                        .gap_1()
                        .child(action("rename-chat", "Rename", Glyph::SquarePen).on_click(
                            cx.listener(move |s, _, w, c| s.open_modal(Modal::Rename(id), w, c)),
                        ))
                        .child(
                            action(
                                "pin-chat",
                                if pinned { "Unpin" } else { "Pin" },
                                if pinned { Glyph::PinOff } else { Glyph::Pin },
                            )
                            .on_click(cx.listener(move |s, _, w, c| s.pin(id, !pinned, w, c))),
                        )
                        .child(
                            action("export-chat", "Export Markdown", Glyph::Download)
                                .on_click(cx.listener(move |s, _, w, c| s.export(id, w, c))),
                        )
                        .child(div().px_3().py_1().child(line(p)))
                        .child(
                            menu_action(
                                "delete-chat",
                                "Delete chat",
                                Icon::from(Glyph::Trash),
                                p.danger,
                                cx,
                            )
                            .text_color(p.danger)
                            .on_click(
                                cx.listener(move |s, _, w, c| {
                                    s.open_modal(Modal::Delete(id), w, c)
                                }),
                            ),
                        ),
                )
            })
    }

    fn pull_status(&self) -> Option<String> {
        let active = self.downloads.active.as_ref()?;
        let mut text = format!("{} · {}", active.candidate.tag(), active.progress.status);
        if let Some((done, total)) = active.progress.bytes {
            text.push_str(&format!(
                " · Layer {} / {}",
                download_size(done),
                download_size(total)
            ));
        }
        if !self.downloads.waiting.is_empty() {
            text.push_str(&format!(" · {} queued", self.downloads.waiting.len()));
        }
        Some(text)
    }

    fn model_status(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (text, action) = if let Some(text) = self.pull_status() {
            (text, "Manage")
        } else if let OllamaCheck::Installing(stage) = self.ollama_check {
            (
                match stage {
                    InstallStage::Downloading(d, t) => {
                        format!("Downloading Ollama · {}%", d * 100 / t)
                    }
                    InstallStage::Starting => "Starting Ollama…".into(),
                    _ => "Installing Ollama…".into(),
                },
                "Manage",
            )
        } else if !self.downloads.failed.is_empty() {
            ("A model download needs attention.".into(), "Manage")
        } else if self.current_model().is_some() {
            return None;
        } else if self.refreshing {
            return Some(sub("Checking local models…", p));
        } else {
            ("No local model selected.".into(), "Find a model")
        };
        Some(
            row()
                .justify_between()
                .px_2()
                .child(clipped(text).text_size(px(13.)).text_color(p.muted))
                .child(
                    label("manage-models", action)
                        .on_click(cx.listener(|s, _, w, c| s.open_settings(Section::Models, w, c))),
                ),
        )
    }

    fn model_suggestions(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use gpui_kit::component::live_region::LiveRegion;
        let mut body = col().gap_3().child(
            row()
                .flex_wrap()
                .children(Purpose::ALL.map(|purpose| {
                    let selected = self.purpose == purpose;
                    label(purpose.label(), purpose.label())
                        .selected(selected)
                        .aria_selected(selected)
                        .custom(option_style(p.accent, cx).active(p.selected))
                        .h(px(32.))
                        .on_click(cx.listener(move |s, _, _, c| {
                            s.purpose = purpose;
                            c.notify();
                        }))
                }))
                .child(
                    label("refresh-model-list", "Refresh")
                        .icon(Icon::empty().path("icons/refresh-cw.svg"))
                        .disabled(self.refreshing || matches!(self.fit_scan, FitScan::Checking))
                        .on_click(cx.listener(|s, _, w, c| {
                            s.fit_scan = FitScan::Idle;
                            s.check_ollama(w, c);
                        })),
                ),
        );
        let mut shown = Vec::new();
        let status = if self.refreshing {
            Some("Checking local models…")
        } else if self.model_error.is_some() {
            Some("Couldn’t read all local models. Check Ollama and refresh.")
        } else {
            match &self.fit_scan {
                FitScan::Idle | FitScan::Checking => Some("Checking this PC…"),
                FitScan::Failed => Some("Couldn’t check this PC."),
                FitScan::Ready(list) => {
                    let mut rows = card(p).p_1();
                    for candidate in list.iter().filter(|c| c.purpose() == self.purpose) {
                        let tag = candidate.tag();
                        let local = self.models.iter().find(|m| m.name == tag);
                        if local.is_some_and(|m| !candidate.matches_installed(m.vision))
                            || self.downloads.busy(tag)
                            || self.downloads.failed.iter().any(|(f, _)| f.tag() == tag)
                        {
                            continue;
                        }
                        let selected = if local.is_some() {
                            self.current_model().is_some_and(|m| m.name == tag)
                        } else {
                            self.selected_downloads.contains(candidate)
                        };
                        let action = if local.is_some() {
                            if selected { "Selected" } else { "Use" }
                        } else if selected {
                            "Added"
                        } else {
                            "Add"
                        };
                        let detail = format!(
                            "{}{}",
                            if shown.is_empty() {
                                "Recommended · "
                            } else {
                                ""
                            },
                            if local.is_some() {
                                "Installed".into()
                            } else {
                                format!("About {}", download_size(candidate.estimated_bytes()))
                            }
                        );
                        shown.push(tag);
                        let choice = candidate.clone();
                        let ready = local.is_some();
                        rows = rows.child(
                            menu_row(SharedString::from(format!("suggest-{tag}")), p.accent, cx)
                                .selected(selected)
                                .aria_selected(selected)
                                .accessibility_label(format!("{action} {tag}, {detail}"))
                                .child(
                                    row()
                                        .w_full()
                                        .child(
                                            col()
                                                .flex_1()
                                                .min_w_0()
                                                .whitespace_normal()
                                                .child(tag.to_owned())
                                                .child(sub(detail, p)),
                                        )
                                        .child(action)
                                        .child(selection_mark(selected, p)),
                                )
                                .on_click(cx.listener(move |s, _, w, c| {
                                    if ready {
                                        s.select_model(choice.tag().into(), w, c);
                                    } else if let Some(i) =
                                        s.selected_downloads.iter().position(|v| v == &choice)
                                    {
                                        s.selected_downloads.remove(i);
                                    } else {
                                        s.selected_downloads.push(choice.clone());
                                    }
                                    c.notify();
                                })),
                        );
                    }
                    if shown.is_empty() {
                        Some("No good match right now. Try another purpose or free up memory.")
                    } else {
                        body = body.child(rows);
                        None
                    }
                }
            }
        };
        if let Some(status) = status {
            body = body.child(LiveRegion::new("model-fit", status).text_color(p.muted));
        }
        if self.can_download() {
            body = body
                .child(
                    row()
                        .flex_wrap()
                        .children(self.selected_downloads.iter().map(|candidate| {
                            let tag = candidate.tag().to_owned();
                            label(
                                SharedString::from(format!("remove-{tag}")),
                                format!("{tag} · Remove"),
                            )
                            .on_click(cx.listener(
                                move |s, _, _, c| {
                                    s.selected_downloads.retain(|v| v.tag() != tag);
                                    c.notify();
                                },
                            ))
                        })),
                )
                .child(sub("From Ollama. Downloads continue in chat.", p));
            if self.onboarding.is_none() {
                body = body.child(
                    row().child(
                        Button::new("download-selected")
                            .label(self.download_label())
                            .primary()
                            .on_click(cx.listener(|s, _, w, c| s.download_selected(w, c))),
                    ),
                );
            }
        }
        if let Some(progress) = self.pull_status() {
            body = body.child(
                row()
                    .child(col().flex_1().min_w_0().child(sub(progress, p)))
                    .child(
                        label("cancel-model", "Cancel").on_click(cx.listener(|s, _, _, _| {
                            if let Some(a) = &s.downloads.active {
                                a.cancel.cancel();
                            }
                        })),
                    ),
            );
        }
        for candidate in &self.downloads.waiting {
            let tag = candidate.tag().to_owned();
            body = body.child(row().justify_between().child(tag.clone()).child(
                label(SharedString::from(format!("dequeue-{tag}")), "Remove").on_click(
                    cx.listener(move |s, _, _, c| {
                        s.downloads.waiting.retain(|v| v.tag() != tag);
                        c.notify();
                    }),
                ),
            ));
        }
        for (candidate, error) in &self.downloads.failed {
            let choice = candidate.clone();
            body = body.child(
                row()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(sub(error.clone(), p).text_color(p.danger)),
                    )
                    .child(
                        label(
                            SharedString::from(format!("retry-{}", candidate.tag())),
                            "Retry",
                        )
                        .on_click(cx.listener(move |s, _, w, c| {
                            s.downloads.enqueue(choice.clone(), &s.models);
                            s.start_next_pull(w, c);
                        })),
                    ),
            );
        }
        if let Some(tag) = &self.model_selection.intended
            && self.model_selection.pending == 0
        {
            let tag = tag.clone();
            body = body.child(
                label("retry-selection", format!("Retry saving {tag}"))
                    .on_click(cx.listener(move |s, _, w, c| s.select_model(tag.clone(), w, c))),
            );
        }
        if self
            .models
            .iter()
            .any(|m| !shown.contains(&m.name.as_str()))
        {
            body = body
                .child(sub("On this computer", p))
                .child(self.model_rows("", &shown, p, cx));
        }
        body
    }

    fn render_model_dropdown(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let value = self.model_query.read(cx).value();
        col()
            .gap_2()
            .child(
                Input::new(&self.model_query)
                    .h(px(40.))
                    .prefix(Icon::from(IconName::Search).small().text_color(p.accent))
                    .aria_label("Search models")
                    .suffix(
                        icon(
                            "refresh-model-picker",
                            "icons/refresh-cw.svg",
                            "Refresh models",
                        )
                        .size(px(24.))
                        .disabled(self.refreshing || self.ollama.is_err())
                        .on_click(cx.listener(|s, _, w, c| s.refresh_models(w, c))),
                    ),
            )
            .child(
                div()
                    .id("model-results")
                    .max_h(px(256.))
                    .overflow_y_scroll()
                    .child(if self.models.is_empty() && self.refreshing {
                        sub("Checking local models…", p).px_2().py_1()
                    } else if self.models.is_empty() && self.model_error.is_some() {
                        sub("Couldn’t load local models. Try refreshing again.", p)
                            .px_2()
                            .py_1()
                    } else {
                        self.model_rows(&value.trim().to_ascii_lowercase(), &[], p, cx)
                    }),
            )
    }

    fn model_rows(&self, query: &str, exclude: &[&str], p: Palette, cx: &mut Context<Self>) -> Div {
        if self.models.is_empty() {
            return sub("No local models installed", p).px_2().py_1();
        }
        let selected = self.current_model().map(|model| model.name.as_str());
        let mut models = self
            .models
            .iter()
            .filter(|model| !exclude.contains(&model.name.as_str()))
            .filter(|model| query.is_empty() || model.name.to_ascii_lowercase().contains(query))
            .peekable();
        if models.peek().is_none() {
            return sub("No matching models", p).px_2().py_1();
        }
        col().gap_1().children(models.map(|model| {
            let name = model.name.clone();
            let checked = selected == Some(name.as_str());
            menu_row(SharedString::from(name.clone()), p.accent, cx)
                .selected(checked)
                .accessibility_label(name.clone())
                .aria_selected(checked)
                .child(
                    row()
                        .w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(14.))
                                .child(name.clone()),
                        )
                        .child(selection_mark(checked, p)),
                )
                .on_click(cx.listener(move |s, _, w, c| s.select_model(name.clone(), w, c)))
        }))
    }
}

pub(super) fn install_progress_bar(
    progress: crate::voice::InstallProgress,
    p: Palette,
) -> Option<Div> {
    if progress.total == 0 || progress.stage == crate::voice::InstallStage::Checking {
        return None;
    }
    let fraction = progress.received.min(progress.total) as f32 / progress.total as f32;
    Some(
        div().h(px(4.)).w_full().rounded(px(2.)).bg(p.line).child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(2.))
                .bg(p.accent),
        ),
    )
}

pub(super) fn setting(
    p: Palette,
    title: &str,
    details: impl Into<SharedString>,
    controls: impl IntoElement,
) -> Div {
    row()
        .justify_between()
        .flex_wrap()
        .gap_3()
        .p_4()
        .child(
            col()
                .flex_1()
                .gap_1()
                .min_w(px(140.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(sub(details, p)),
        )
        .child(controls)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_RAIL_WIDTH, Instant, RailMotion, clamp_rail_width, px};

    #[test]
    fn sidebar_reverses_from_its_current_position() {
        let start = Instant::now();
        let opening = RailMotion {
            compact: false,
            open: true,
            from: 0.,
            start,
        };
        let midpoint = start + RailMotion::DURATION / 2;
        let position = opening.progress(false, true, midpoint).unwrap();
        assert_eq!(position, 0.5);
        let early = opening
            .progress(false, true, start + RailMotion::DURATION / 10)
            .unwrap();
        let late = opening
            .progress(false, true, start + RailMotion::DURATION * 9 / 10)
            .unwrap();
        assert!(early > 0. && early < 0.1);
        assert!(late > 0.9 && late < 1.);
        assert_eq!(opening.progress(true, true, midpoint), None);
        assert_eq!(opening.progress(false, false, midpoint), None);

        let closing = RailMotion {
            open: false,
            from: position,
            start: midpoint,
            ..opening
        };
        assert_eq!(closing.progress(false, false, midpoint), Some(position));
        let closing_midpoint = midpoint + RailMotion::DURATION / 2;
        let position_after = closing.progress(false, false, closing_midpoint).unwrap();
        assert!(position_after > 0. && position_after < position);
        assert_eq!(
            closing.progress(false, false, midpoint + RailMotion::DURATION),
            None
        );
    }

    #[test]
    fn desktop_sidebar_stays_within_bounds_and_leaves_room_for_chat() {
        assert_eq!(clamp_rail_width(px(0.), px(820.)), px(192.));
        assert_eq!(
            clamp_rail_width(DEFAULT_RAIL_WIDTH, px(820.)),
            DEFAULT_RAIL_WIDTH
        );
        assert_eq!(clamp_rail_width(px(400.), px(820.)), px(340.));
        assert_eq!(clamp_rail_width(px(500.), px(1100.)), px(400.));
    }
}
