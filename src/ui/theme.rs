use gpui_kit::{
    component::{Theme, ThemeMode},
    *,
};

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub canvas: Hsla,
    pub rail: Hsla,
    pub surface: Hsla,
    pub elevated: Hsla,
    pub composer: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub attention: Hsla,
    pub danger: Hsla,
    pub line: Hsla,
    pub success: Hsla,
    pub dark: bool,
}

pub(super) const THEMES: [(&str, &str); 4] = [
    ("mocha", "Mocha"),
    ("latte", "Latte"),
    ("frappe", "Frappé"),
    ("system", "System"),
];
pub(super) const FONTS: [(&str, &str); 3] = [
    ("system", "System UI"),
    ("inter", "Inter"),
    ("mono", "JetBrains Mono"),
];

impl Palette {
    pub fn resolve(choice: &str, appearance: WindowAppearance) -> Self {
        let dark = match choice {
            "latte" | "light" => false,
            "system" => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            _ => true,
        };
        let [
            canvas,
            rail,
            surface,
            elevated,
            composer,
            ink,
            muted,
            accent,
            on_accent,
            attention,
            danger,
            line,
            success,
        ] = if !dark {
            [
                0xeff1f5, 0xe6e9ef, 0xfdfdfe, 0xdce0e8, 0xffffff, 0x4c4f69, 0x5c5f77, 0x1e66f5,
                0xffffff, 0xb54708, 0xd20f39, 0xccd0da, 0x2d7a1e,
            ]
        } else if choice == "frappe" {
            [
                0x303446, 0x292c3c, 0x414559, 0x51576d, 0x292c3c, 0xc6d0f5, 0xa5adce, 0xbabbf1,
                0x232634, 0xef9f76, 0xe78284, 0x4b5067, 0xa6d189,
            ]
        } else {
            [
                0x1e1e2e, 0x181825, 0x2b2c3e, 0x45475a, 0x181825, 0xcdd6f4, 0xbac2de, 0x89b4fa,
                0x11111b, 0xfab387, 0xf38ba8, 0x38394e, 0xa6e3a1,
            ]
        };
        Self {
            canvas: rgb(canvas).into(),
            rail: rgb(rail).into(),
            surface: rgb(surface).into(),
            elevated: rgb(elevated).into(),
            composer: rgb(composer).into(),
            ink: rgb(ink).into(),
            muted: rgb(muted).into(),
            accent: rgb(accent).into(),
            on_accent: rgb(on_accent).into(),
            attention: rgb(attention).into(),
            danger: rgb(danger).into(),
            line: rgb(line).into(),
            success: rgb(success).into(),
            dark,
        }
    }

    pub fn apply(self, font: &str, reduced: bool, window: &mut Window, cx: &mut App) {
        let platform_font = if cfg!(target_os = "windows") {
            "Segoe UI"
        } else {
            "sans-serif"
        };
        let family = match font {
            "inter" => "Inter",
            "mono" => "JetBrains Mono",
            _ => platform_font,
        };
        let mode = if self.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
        Theme::update(cx, |t| {
            t.font_family = family.into();
            t.mono_font_family = "JetBrains Mono".into();
            t.radius = px(8.);
            t.background = self.canvas;
            t.foreground = self.ink;
            t.muted = self.surface;
            t.muted_foreground = self.muted;
            t.border = self.line;
            t.input = self.line;
            t.ring = self.accent;
            t.caret = self.accent;
            t.selection = self.accent.opacity(0.31);
            t.link = self.accent;
            t.link_hover = self.accent;
            t.accent = self.surface;
            t.accent_foreground = self.ink;
            t.primary = self.accent;
            t.primary_foreground = self.on_accent;
            t.primary_hover = self.accent.opacity(0.9);
            t.button_primary = self.accent;
            t.button_primary_foreground = self.on_accent;
            t.button_primary_hover = t.primary_hover;
            t.button_primary_active = t.primary_hover;
            t.button = self.surface;
            t.button_foreground = self.ink;
            t.button_hover = self.elevated;
            t.secondary_foreground = self.ink;
            t.secondary_active = self.accent.opacity(0.18);
            t.button_active = t.secondary_active;
            t.button_secondary = self.surface;
            t.button_secondary_hover = self.elevated;
            t.button_secondary_active = t.secondary_active;
            t.button_secondary_foreground = self.ink;
            t.sidebar = self.rail;
            t.sidebar_border = self.line;
            t.sidebar_foreground = self.ink;
            t.title_bar = self.rail;
            t.title_bar_border = self.line;
            t.popover = self.surface;
            t.popover_foreground = self.ink;
            t.scrollbar_thumb = self.elevated;
            t.scrollbar_thumb_hover = self.muted;
            t.danger = self.danger;
            t.warning = self.attention;
            t.success = self.success;
            t.table = self.surface;
            t.table_head = self.rail;
            t.table_head_foreground = self.muted;
            t.table_row_border = self.line;
        });
        cx.set_reduce_motion(reduced);
        window.refresh();
    }
}
