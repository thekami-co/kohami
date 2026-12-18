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
    pub selected: Hsla,
    pub bubble: Hsla,
    pub composer: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub attention: Hsla,
    pub danger: Hsla,
    pub line: Hsla,
    pub success: Hsla,
    pub keyword: Hsla,
    pub dark: bool,
    pub pleat: bool,
}

const INK: u32 = 0x30234f;
pub(super) const LIME: u32 = 0xc1ff72;
pub(super) const LILAC: u32 = 0xcba6f7;

pub(super) const THEMES: [(&str, &str); 6] = [
    ("system", "System"),
    ("kohami-light", "Kohami Light"),
    ("kohami-dark", "Kohami Dark"),
    ("latte", "Latte"),
    ("mocha", "Mocha"),
    ("frappe", "Frappé"),
];
pub(super) const CODE_FONT: &str = "Maple Mono";
pub(super) const FONTS: [(&str, &str); 3] = [
    ("geist", "Geist Sans"),
    ("system-ui", "System UI"),
    ("mono", CODE_FONT),
];

impl Palette {
    pub fn resolve(choice: &str, appearance: WindowAppearance) -> Self {
        let choice = match (choice, appearance) {
            ("system", WindowAppearance::Dark | WindowAppearance::VibrantDark) => "kohami-dark",
            ("system", _) => "kohami-light",
            _ => choice,
        };
        let dark = !matches!(choice, "kohami-light" | "latte" | "light");
        let [
            canvas,
            rail,
            surface,
            elevated,
            composer,
            ink,
            muted,
            accent,
            on_primary,
            attention,
            danger,
            line,
            success,
            keyword,
        ] = match choice {
            "kohami-light" => [
                0xfafaff, 0xefedfc, 0xffffff, 0xe9e5f9, 0xffffff, INK, 0x605a78, 0x5c3d99, LIME,
                0x884912, 0xa72d52, 0xddd9ee, 0x26694f, 0x96387b,
            ],
            "kohami-dark" => [
                0x151623, 0x10111c, 0x202132, 0x303249, 0x25263b, 0xf2efff, 0xb2b1cc, LILAC, INK,
                0xfab387, 0xff99b1, 0x35364d, 0x8bd9af, 0xf2a7cd,
            ],
            "latte" | "light" => [
                0xeff1f5, 0xe6e9ef, 0xfdfdfe, 0xdce0e8, 0xffffff, 0x4c4f69, 0x5c5f77, 0x1e66f5,
                0xffffff, 0xb54708, 0xd20f39, 0xccd0da, 0x2d7a1e, 0x8839ef,
            ],
            "frappe" => [
                0x303446, 0x292c3c, 0x414559, 0x51576d, 0x292c3c, 0xc6d0f5, 0xa5adce, 0xbabbf1,
                0x232634, 0xef9f76, 0xe78284, 0x4b5067, 0xa6d189, 0xcba6f7,
            ],
            _ => [
                0x1e1e2e, 0x181825, 0x2b2c3e, 0x45475a, 0x181825, 0xcdd6f4, 0xbac2de, 0x89b4fa,
                0x11111b, 0xfab387, 0xf38ba8, 0x38394e, 0xa6e3a1, 0xcba6f7,
            ],
        };
        let (selected, bubble, primary, pleat) = match choice {
            "kohami-light" => (0xe0d2fa, 0xebe2fc, INK, true),
            "kohami-dark" => (0x3d345d, 0x373055, LIME, true),
            _ => (surface, surface, accent, false),
        };
        Self {
            canvas: rgb(canvas).into(),
            rail: rgb(rail).into(),
            surface: rgb(surface).into(),
            elevated: rgb(elevated).into(),
            selected: rgb(selected).into(),
            bubble: rgb(bubble).into(),
            composer: rgb(composer).into(),
            ink: rgb(ink).into(),
            muted: rgb(muted).into(),
            accent: rgb(accent).into(),
            primary: rgb(primary).into(),
            on_primary: rgb(on_primary).into(),
            attention: rgb(attention).into(),
            danger: rgb(danger).into(),
            line: rgb(line).into(),
            success: rgb(success).into(),
            keyword: rgb(keyword).into(),
            dark,
            pleat,
        }
    }

    pub fn apply(self, font: &str, reduced: bool, window: &mut Window, cx: &mut App) {
        let platform_font = if cfg!(target_os = "windows") {
            "Segoe UI"
        } else {
            "sans-serif"
        };
        let family = match font {
            "system-ui" => platform_font,
            "mono" => CODE_FONT,
            _ => "Geist",
        };
        let mode = if self.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
        Theme::update(cx, |t| {
            t.font_family = family.into();
            t.mono_font_family = CODE_FONT.into();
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
            t.link_active = self.accent;
            t.accent = self.surface;
            t.accent_foreground = self.ink;
            t.primary = self.primary;
            t.primary_foreground = self.on_primary;
            t.primary_hover = self.primary.opacity(0.9);
            t.button_primary = self.primary;
            t.button_primary_foreground = self.on_primary;
            t.button_primary_hover = t.primary_hover;
            t.button_primary_active = t.primary_hover;
            t.button = self.surface;
            t.button_foreground = self.ink;
            t.button_hover = self.elevated;
            t.secondary = self.surface;
            t.secondary_hover = self.elevated;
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
            t.button_danger = self.danger;
            t.button_danger_foreground = self.canvas;
            t.button_danger_hover = self.danger.opacity(0.9);
            t.button_danger_active = t.button_danger_hover;
            t.warning = self.attention;
            t.success = self.success;
            t.table = self.surface;
            t.table_hover = self.elevated;
            t.table_head = self.rail;
            t.table_head_foreground = self.muted;
            t.table_row_border = self.line;
        });
        super::syntax::install(self, cx);
        cx.set_reduce_motion(reduced);
        window.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::{Palette, WindowAppearance};

    #[test]
    fn system_tracks_appearance_but_fixed_themes_do_not() {
        for (appearance, fixed, dark) in [
            (WindowAppearance::Light, "kohami-light", false),
            (WindowAppearance::VibrantLight, "kohami-light", false),
            (WindowAppearance::Dark, "kohami-dark", true),
            (WindowAppearance::VibrantDark, "kohami-dark", true),
        ] {
            let system = Palette::resolve("system", appearance);
            let opposite = if dark {
                WindowAppearance::Light
            } else {
                WindowAppearance::Dark
            };
            let pinned = Palette::resolve(fixed, opposite);
            assert_eq!(system.dark, dark);
            assert_eq!(system.canvas, pinned.canvas);
            assert_eq!(system.accent, pinned.accent);
        }
    }
}
