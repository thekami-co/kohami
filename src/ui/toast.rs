use super::*;
use gpui_kit::component::{
    WindowExt as _,
    live_region::LiveRegion,
    notification::{Notification, NotificationType},
};

pub(super) enum ToastKind {
    Info,
    Success,
    Error,
}

struct AppToast;

impl Kohami {
    pub(super) fn show_toast(
        &mut self,
        kind: ToastKind,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let tone = match kind {
            ToastKind::Info => NotificationType::Info,
            ToastKind::Success => NotificationType::Success,
            ToastKind::Error => NotificationType::Error,
        };
        let message = message.into();
        let notification = Notification::new()
            .id::<AppToast>()
            .with_type(tone)
            .content(move |_, _, _| {
                LiveRegion::new("toast-message", message.clone())
                    .text_sm()
                    .line_height(rems(1.25))
                    .into_any_element()
            });
        let window = self.window;
        // Some producers run without a window context; wait until it can be borrowed.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                window.push_notification(notification, cx);
            });
        });
        cx.notify();
    }
}
