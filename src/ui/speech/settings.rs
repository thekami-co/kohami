#[path = "library.rs"]
mod library;

use super::*;
use crate::voice::{CustomVoice, InstallStage, Pack};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    Icon, IconName,
    menu::{DropdownMenu, PopupMenuItem},
};
use std::path::{Path, PathBuf};

pub(super) fn resolve_voice(model: &str) -> Option<CustomVoice> {
    library::resolve(&library::model_folder().ok()?, Path::new(model))
}

fn tuning_menu<T, I>(
    id: &'static str,
    label: &'static str,
    current: T,
    options: I,
    format: fn(T) -> String,
    set: fn(&mut RvcTuning, T),
    cx: &mut Context<Kohami>,
) -> impl IntoElement + use<T, I>
where
    T: Copy + Eq + Send + 'static,
    I: Iterator<Item = T> + Clone + 'static,
{
    let value = format(current);
    let weak = cx.weak_entity();
    Button::new(id)
        .ghost()
        .small()
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(value)
                .child(Icon::from(IconName::ChevronDown).small()),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let menu = menu
                .accessibility_label(label)
                .max_h(px(252.))
                .scrollable(true);
            options.clone().fold(menu, |menu, option| {
                let app = weak.clone();
                menu.item(
                    PopupMenuItem::new(format(option))
                        .checked(current == option)
                        .on_click(move |_, window, cx| {
                            let _ = app.update(cx, |s, cx| {
                                s.save_settings(
                                    move |s| set(&mut s.rvc_tuning, option),
                                    window,
                                    cx,
                                );
                            });
                        }),
                )
            })
        })
}

impl Kohami {
    fn select_voice(&mut self, model: Option<&Path>, window: &mut Window, cx: &mut Context<Self>) {
        let (model, index) = if let Some(path) = model {
            let Some(voice) = path.to_str().and_then(resolve_voice) else {
                self.show_toast(
                    ToastKind::Error,
                    "That voice is no longer available. Check its files and reopen the selector.",
                    cx,
                );
                return;
            };
            let persisted = |path: PathBuf| {
                path.into_os_string()
                    .into_string()
                    .expect("discovered paths are UTF-8")
            };
            (Some(persisted(voice.model)), voice.index.map(persisted))
        } else {
            (None, None)
        };
        self.save_settings(
            move |s| {
                s.rvc_enabled = model.is_some();
                s.rvc_model = model;
                s.rvc_index = index;
            },
            window,
            cx,
        );
    }

    fn assistant_voice_selector(
        &self,
        selected: Option<CustomVoice>,
        custom_enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name = selected
            .as_ref()
            .and_then(|voice| voice.model.parent()?.file_name()?.to_str())
            .unwrap_or(if custom_enabled {
                "RVC voice unavailable"
            } else {
                "Supertonic 3 (local)"
            })
            .to_owned();
        let weak = cx.weak_entity();
        Button::new("assistant-voice-selector")
            .ghost()
            .small()
            .accessibility_label(format!("Assistant voice: {name}"))
            .tooltip(name.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().max_w(px(180.)).truncate().child(name))
                    .child(Icon::from(IconName::ChevronDown).small()),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let local = weak.clone();
                let menu = menu
                    .accessibility_label("Assistant voice")
                    .max_w(px(284.))
                    .max_h(px(240.))
                    .scrollable(true)
                    .item(
                        PopupMenuItem::new("Supertonic 3 (local)")
                            .checked(!custom_enabled)
                            .on_click(move |_, window, cx| {
                                let _ = local.update(cx, |s, cx| s.select_voice(None, window, cx));
                            }),
                    );
                match library::model_folder().and_then(|root| library::discover(&root)) {
                    Ok(voices) if !voices.is_empty() => {
                        voices.into_iter().fold(menu, |menu, (name, voice)| {
                            let app = weak.clone();
                            let checked = selected.as_ref().is_some_and(|s| s.model == voice.model);
                            menu.item(PopupMenuItem::new(name).checked(checked).on_click(
                                move |_, window, cx| {
                                    let _ = app.update(cx, |s, cx| {
                                        s.select_voice(Some(&voice.model), window, cx);
                                    });
                                },
                            ))
                        })
                    }
                    Ok(_) => menu.item(PopupMenuItem::new("No voices found").disabled(true)),
                    Err(_) => menu
                        .item(PopupMenuItem::new("Can't read the RVC model folder").disabled(true)),
                }
            })
    }

    pub(in crate::ui) fn voice_install_controls(
        &self,
        pack: Pack,
        cx: &mut Context<Self>,
    ) -> Option<(String, Button, InstallProgress)> {
        let (active, cancel, progress) = self.speech.install.as_ref()?;
        if *active != pack {
            return None;
        }
        let details = if cancel.is_cancelled() {
            "Cancelling…".into()
        } else {
            match progress.stage {
                InstallStage::Checking => "Checking files…".into(),
                InstallStage::Downloading => format!(
                    "Downloading · {} / {} MB",
                    progress.received / 1_000_000,
                    progress.total.div_ceil(1_000_000)
                ),
                InstallStage::Extracting => "Preparing voice files…".into(),
                InstallStage::Loading => "Checking voice support…".into(),
                InstallStage::Installed => "Finishing installation…".into(),
            }
        };
        let button = Button::new(if pack == Pack::Supertonic {
            "cancel-supertonic-install"
        } else {
            "cancel-voice-install"
        })
        .label("Cancel")
        .accessibility_label("Cancel voice installation")
        .disabled(cancel.is_cancelled())
        .on_click(cx.listener(|s, _, _, cx| {
            s.speech.cancel_voice_install();
            cx.notify();
        }));
        Some((details, button, *progress))
    }

    fn render_voice_support(&self, pack: Pack, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let service = self.speech.service.as_ref()?;
        let supertonic = pack == Pack::Supertonic;
        let (details, button) =
            if let Some((details, button, _)) = self.voice_install_controls(pack, cx) {
                (details, button)
            } else {
                let ready = service.ready(pack);
                (
                    if ready {
                        "Installed on this device."
                    } else if supertonic {
                        "Read replies aloud using Supertonic 3 on your CPU."
                    } else {
                        "Install the files needed to use an RVC voice on your GPU."
                    }
                    .into(),
                    Button::new(if supertonic {
                        "supertonic-install"
                    } else {
                        "voice-install"
                    })
                    .label(match (supertonic, ready) {
                        (true, true) => "Repair local voice",
                        (true, false) => "Set up local voice",
                        (false, true) => "Repair voice support",
                        (false, false) => "Install voice support",
                    })
                    .disabled(self.speech.voice_installing() || self.updates.updating_voice())
                    .on_click(cx.listener(move |s, _, w, c| {
                        s.open_modal(Modal::InstallVoice(pack), w, c);
                    })),
                )
            };
        Some(crate::ui::render::setting(
            p,
            if supertonic {
                "Local voice"
            } else {
                "RVC voice support"
            },
            details,
            button.ghost().small(),
        ))
    }

    pub(in crate::ui) fn render_voice_settings(
        &self,
        p: Palette,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved = self.settings.as_ref().filter(|s| s.rvc_enabled);
        let selected = saved
            .and_then(|s| s.rvc_model.as_deref())
            .and_then(resolve_voice);
        let details = if saved.is_some() && selected.is_none() {
            "The selected voice is unavailable. Restore its files or choose another voice."
        } else if saved.is_some() {
            "Microsoft Aria receives spoken text. RVC converts it on this device."
        } else {
            "Supertonic 3 runs on this device. You can choose a custom RVC voice instead."
        };
        let spoken = self.settings.as_ref().is_some_and(|s| s.speak_replies);
        let tuning = saved.filter(|_| selected.is_some()).map(|s| s.rvc_tuning);
        let has_index = selected.as_ref().is_some_and(|voice| voice.index.is_some());

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.muted)
                    .child("Voice & audio"),
            )
            .when(self.updates.updating_voice(), |body| {
                body.child(
                    Button::new("manage-voice-update")
                        .small()
                        .label("Updating voice files… View progress")
                        .on_click(cx.listener(|s, _, w, c| s.section(Section::Updates, w, c))),
                )
            })
            .children(self.render_dictation_install(true, p, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.surface)
                    .child(crate::ui::render::setting(
                        p,
                        "Assistant voice",
                        details,
                        self.assistant_voice_selector(selected, saved.is_some(), cx),
                    ))
                    .when_some(tuning, |card, tuning| {
                        card.child(div().h(px(1.)).bg(p.line))
                            .child(crate::ui::render::setting(
                                p,
                                "Pitch shift",
                                "Raise or lower the voice in semitones. Try +6 for a higher voice.",
                                tuning_menu(
                                    "rvc-pitch",
                                    "Pitch shift",
                                    tuning.pitch,
                                    -12..=12,
                                    |pitch| if pitch > 0 {
                                        format!("+{pitch} semitones")
                                    } else {
                                        format!("{pitch} semitones")
                                    },
                                    |tuning, pitch| tuning.pitch = pitch,
                                    cx,
                                ),
                            ))
                            .when(has_index, |card| {
                                card.child(div().h(px(1.)).bg(p.line)).child(
                                    crate::ui::render::setting(
                                        p,
                                        "Index mix",
                                        "How strongly to use the voice’s index file. Set 0% to skip it.",
                                        tuning_menu(
                                            "rvc-index-mix",
                                            "Index mix",
                                            tuning.index_mix,
                                            [0, 10, 20, 30, 40, 50, 60, 66, 70, 80, 90, 100].into_iter(),
                                            |mix| format!("{mix}%"),
                                            |tuning, mix| tuning.index_mix = mix,
                                            cx,
                                        ),
                                    ),
                                )
                            })
                    })
                    .child(div().h(px(1.)).bg(p.line))
                    .child(crate::ui::render::setting(
                        p,
                        "Voice files",
                        "Use trusted models only. Put one .pth file and, optionally, one .index file in each voice folder. Reopen the selector after copying files.",
                        Button::new("open-rvc-model-folder")
                            .ghost()
                            .small()
                            .label("Open RVC model folder")
                            .on_click(cx.listener(|s, _, _, cx| {
                                match library::create_model_folder() {
                                    Ok(folder) => cx.open_with_system(&folder),
                                    Err(error) => {
                                        s.show_toast(
                                            ToastKind::Error,
                                            format!("Couldn't open the RVC model folder: {error}"),
                                            cx,
                                        );
                                    }
                                }
                            })),
                    ))
                    .child(div().h(px(1.)).bg(p.line))
                    .child(crate::ui::render::setting(
                        p,
                        "Speak replies",
                        if saved.is_some() {
                            "Automatically send completed replies to Microsoft Aria to read aloud. Calls always speak."
                        } else {
                            "Automatically read completed replies aloud on this device. Calls always speak."
                        },
                        Button::new("speak-replies")
                            .ghost()
                            .small()
                            .label(if spoken { "On" } else { "Off" })
                            .accessibility_label(if spoken {
                                "Speak replies: On"
                            } else {
                                "Speak replies: Off"
                            })
                            .toggled(spoken)
                            .on_click(cx.listener(|s, _, w, c| {
                                s.save_settings(|s| s.speak_replies = !s.speak_replies, w, c)
                            })),
                    ))
                    .when_some(
                        self.render_voice_support(Pack::Supertonic, p, cx),
                        |card, support| card.child(div().h(px(1.)).bg(p.line)).child(support),
                    )
                    .when(
                        saved.is_some()
                            || matches!(self.speech.install, Some((Pack::Rvc, ..))),
                        |card| card.when_some(
                            self.render_voice_support(Pack::Rvc, p, cx),
                            |card, support| card.child(div().h(px(1.)).bg(p.line)).child(support),
                        ),
                    ),
            )
    }
}
