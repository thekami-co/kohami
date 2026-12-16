use super::*;
use crate::{
    ui::updates::{Offer, Status},
    updates::{SUPPORTED, VERSION},
    voice::{InstallProgress, InstallStage},
};
use gpui_kit::{base::Disableable as _, component::live_region::LiveRegion};

const FINISH: &str = if cfg!(windows) {
    "Close Kohami and follow the installer to finish updating."
} else {
    "Restart Kohami to use the new version."
};

impl Offer {
    fn title(&self) -> String {
        match self {
            Self::Desktop(release) => format!("Kohami {} is available", release.tag),
            Self::Voice(_) => "Voice update available".into(),
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Desktop(release) => format!(
                "{} from GitHub. {}",
                download_size(release.bytes),
                if cfg!(windows) {
                    "The download opens an installer."
                } else {
                    "The update replaces this AppImage. Restart when you’re ready."
                }
            ),
            Self::Voice(bytes) => format!(
                "Up to {} for the voice files you already use. Voice will be unavailable during the update.",
                download_size(*bytes)
            ),
        }
    }
}

fn progress_text(progress: InstallProgress) -> String {
    match progress.stage {
        InstallStage::Checking => "Preparing update…".into(),
        InstallStage::Downloading if progress.total == 0 => {
            format!("{} downloaded", download_size(progress.received))
        }
        InstallStage::Downloading if progress.received >= progress.total => {
            "Verifying download…".into()
        }
        InstallStage::Downloading => format!(
            "Downloading · {} of {}",
            download_size(progress.received),
            download_size(progress.total),
        ),
        InstallStage::Extracting => "Preparing voice files…".into(),
        InstallStage::Loading => "Checking voice support…".into(),
        InstallStage::Installed => "Finishing update…".into(),
    }
}

impl Kohami {
    pub(super) fn update_notice(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.updates.deferred || self.speech.active() {
            return None;
        }
        let (message, action, dismiss) = match &self.updates.status {
            Status::Available(offer) => {
                let size = match offer {
                    Offer::Desktop(release) => download_size(release.bytes),
                    Offer::Voice(bytes) => format!("up to {}", download_size(*bytes)),
                };
                (
                    format!("{} · {size}", offer.title()),
                    "Review update",
                    "Later",
                )
            }
            Status::Retry(_, Some(_)) => ("Update failed".into(), "View details", "Later"),
            Status::Installing {
                cancel, progress, ..
            } => (
                if cancel.is_cancelled() {
                    "Cancelling update…".into()
                } else {
                    progress_text(*progress)
                },
                "View update",
                "Hide",
            ),
            Status::Restart => (FINISH.into(), "View update", "Later"),
            _ => return None,
        };
        Some(
            row()
                .flex_shrink_0()
                .px_4()
                .py_2()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.line)
                .child(
                    Icon::empty()
                        .path("icons/download.svg")
                        .small()
                        .text_color(p.accent),
                )
                .child(div().flex_1().min_w_0().text_size(px(13.)).child(
                    if matches!(self.updates.status, Status::Installing { .. }) {
                        div().child(message).into_any_element()
                    } else {
                        LiveRegion::new("update-notice", message).into_any_element()
                    },
                ))
                .child(
                    label("hide-update", dismiss).on_click(cx.listener(|s, _, _, c| {
                        s.updates.deferred = true;
                        c.notify();
                    })),
                )
                .child(
                    primary("review-update", action).on_click(cx.listener(|s, _, w, c| {
                        s.open_settings(Section::Updates, w, c);
                    })),
                ),
        )
    }

    pub(super) fn render_updates(
        &self,
        settings: &Settings,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let auto = settings.auto_updates;
        let status = &self.updates.status;
        let checking = matches!(status, Status::Checking { .. });
        let mut content = card(p).p_3().gap_2().child(
            row()
                .justify_between()
                .flex_wrap()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Kohami {VERSION}")),
                )
                .when(
                    !matches!(status, Status::Installing { .. } | Status::Restart),
                    |r| {
                        r.child(
                            label(
                                "check-updates",
                                if checking {
                                    "Checking…"
                                } else if matches!(status, Status::CheckFailed(_)) {
                                    "Retry check"
                                } else {
                                    "Check for updates"
                                },
                            )
                            .disabled(checking)
                            .on_click(cx.listener(|s, _, w, c| s.check_updates(false, w, c))),
                        )
                    },
                ),
        );
        if !SUPPORTED {
            content = content.child(sub("This build can only check for voice updates.", p));
        }
        content = match status {
            Status::Idle | Status::Checking { .. } => content,
            Status::Current => content.child(LiveRegion::new(
                "up-to-date",
                if SUPPORTED {
                    "Kohami and installed voice files are up to date."
                } else {
                    "No updates found for installed voice files."
                },
            )),
            Status::CheckFailed(message) => content.child(
                LiveRegion::new(
                    "update-check-failed",
                    format!("Couldn’t check for updates. {message}"),
                )
                .text_color(p.danger),
            ),
            Status::Available(offer) | Status::Retry(offer, _) => {
                let blocked = self.update_blocked();
                let action = if matches!(status, Status::Retry(..)) {
                    "Retry update"
                } else if cfg!(windows) && matches!(offer, Offer::Desktop(_)) {
                    "Download and open installer"
                } else {
                    "Download and install"
                };
                content
                    .child(line(p))
                    .child(
                        LiveRegion::new("update-available", offer.title())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(sub(offer.detail(), p))
                    .child(sub(
                        "Kohami verifies the SHA-256 checksum before installation.",
                        p,
                    ))
                    .when_some(
                        match status {
                            Status::Retry(_, Some(error)) => Some(
                                LiveRegion::new("update-error", format!("Update failed. {error}"))
                                    .text_color(p.danger),
                            ),
                            Status::Retry(_, None) => {
                                Some(LiveRegion::new("update-cancelled", "Update cancelled."))
                            }
                            _ => None,
                        },
                        |d, message| d.child(message),
                    )
                    .when(blocked, |d| {
                        d.child(sub("Finish voice setup or playback before updating.", p))
                    })
                    .child(
                        row()
                            .justify_end()
                            .flex_wrap()
                            .child(label("update-later", "Later").on_click(cx.listener(
                                |s, _, w, c| {
                                    s.updates.deferred = true;
                                    s.back(w, c);
                                },
                            )))
                            .child(
                                primary("install-update", action)
                                    .disabled(blocked)
                                    .on_click(cx.listener(|s, _, w, c| s.install_update(w, c))),
                            ),
                    )
            }
            Status::Installing {
                cancel, progress, ..
            } => content
                .child(line(p))
                .child(
                    row()
                        .justify_between()
                        .flex_wrap()
                        .child(if cancel.is_cancelled() {
                            "Cancelling…".into()
                        } else {
                            progress_text(*progress)
                        })
                        .child(
                            label("cancel-update", "Cancel")
                                .disabled(cancel.is_cancelled())
                                .on_click(cx.listener(|s, _, _, c| {
                                    s.updates.cancel();
                                    c.notify();
                                })),
                        ),
                )
                .children(install_progress_bar(*progress, p)),
            Status::Restart => content.child(LiveRegion::new("update-ready", FINISH)),
            Status::VoiceUpdated => {
                content.child(LiveRegion::new("voice-updated", "Voice files updated."))
            }
        };
        col()
            .gap_3()
            .child(caption("Updates", p))
            .child(card(p).child(setting(
                p,
                "Automatically check for updates",
                if !auto {
                    "Kohami only checks when you select Check for updates."
                } else if SUPPORTED {
                    "Check GitHub and installed voice files at startup and every 6 hours. Downloads always need your approval."
                } else {
                    "Check installed voice files at startup and every 6 hours. Downloads always need your approval."
                },
                label("automatic-updates", if auto { "On" } else { "Off" })
                    .accessibility_label("Automatically check for updates")
                    .toggled(auto)
                    .on_click(cx.listener(|s, _, w, c| {
                        s.save_settings(|s| s.auto_updates = !s.auto_updates, w, c);
                    })),
            )))
            .child(content)
    }
}
