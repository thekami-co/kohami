#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod brand;
mod chat;
mod completion;
mod ollama;
mod store;
mod tools;
mod ui;
mod updates;
mod voice;

use gpui_kit::*;
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    ChatIcons,
    [
        Brain,
        Download,
        Image,
        MessageSquare,
        Phone,
        Pin,
        PinOff,
        Plug,
        RefreshCw,
        SquarePen,
        Trash,
        Volume2,
        X
    ]
);

struct KohamiAssets;
impl AssetSource for KohamiAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        match ChatIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ChatIcons.list(path)?);
        Ok(paths)
    }
}

fn main() -> anyhow::Result<()> {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|s| s.to_str())
    {
        Some(voice::dictation::WORKER_ARG) => return voice::dictation::serve(),
        Some(voice::worker::SPEECH_ARG) => return voice::worker::serve(),
        _ => {}
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let handle = runtime.handle().clone();
    gpui_kit::application()
        .with_assets(KohamiAssets)
        .run(move |cx| {
            let _ = cx.text_system().add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter.ttf")),
                std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono.ttf")),
            ]);
            gpui_kit::init(cx);
            ui::bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(640.), px(480.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Kohami".into()),
                        ..gpui_kit::component::TitleBar::title_bar_options()
                    }),
                    window_decorations: Some(WindowDecorations::Client),
                    app_id: Some("app.kohami.Kohami".into()),
                    ..gpui_kit::component::TitleBar::window_options()
                },
                cx,
                move |window, cx| cx.new(|cx| ui::Kohami::new(handle, window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}
