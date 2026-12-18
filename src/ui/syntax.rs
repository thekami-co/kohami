use std::{cell::RefCell, collections::HashMap, ops::Range};

use gpui_kit::{
    App, HighlightStyle,
    base::{TextViewDefaults, input::HighlightStyleResolver, text::CodeBlock},
    component::{
        Rope,
        highlighter::{Language, SyntaxHighlighter},
    },
    rgb,
};

use super::Palette;

pub(super) fn install(palette: Palette, cx: &mut App) {
    // GPUI caches each block's runs by callback identity. Replace it on theme changes only.
    TextViewDefaults::global(cx)
        .with_code_block_highlighter(move |block| highlight(block, palette))
        .install(cx);
}

fn language(tag: &str) -> Language {
    let lowercase;
    let tag = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
        lowercase = tag.to_ascii_lowercase();
        &lowercase
    } else {
        tag
    };
    match tag {
        "shell" | "zsh" => Language::Bash,
        "python3" => Language::Python,
        "golang" => Language::Go,
        "jsx" => Language::Tsx,
        _ => Language::from_str(tag),
    }
}

fn highlight(block: &CodeBlock, palette: Palette) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(lang) = block.lang().as_deref().map(language) else {
        return Vec::new();
    };
    if lang == Language::Plain {
        return Vec::new();
    }

    // Bound parser reuse by compiled grammar, not arbitrary model-generated fence tags.
    thread_local! {
        static PARSERS: RefCell<HashMap<Language, SyntaxHighlighter>> = RefCell::default();
    }
    PARSERS.with_borrow_mut(|parsers| {
        let parser = parsers
            .entry(lang)
            .or_insert_with(|| SyntaxHighlighter::new(lang.name()));
        let code = block.code();
        parser.update(None, &Rope::from_str(&code), None);
        parser.styles(&(0..code.len()), &palette)
    })
}

impl HighlightStyleResolver for Palette {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        let color = match name.split('.').next()? {
            "keyword" | "preproc" | "tag" => self.keyword,
            "type" | "constructor" | "enum" => {
                rgb(if self.dark { 0xf9e2af } else { 0x895300 }).into()
            }
            "function" | "property" | "attribute" => self.accent,
            "string" => self.success,
            // Lift these two tones above 4.5:1 on Frappé's lighter code surface.
            "number" | "boolean" | "constant" => self.attention.blend(self.ink.opacity(0.2)),
            "comment" => self.muted.blend(self.ink.opacity(0.25)),
            _ => return None,
        };
        Some(HighlightStyle {
            color: Some(color),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::WindowAppearance;

    #[test]
    fn recolors_cached_unicode_code_after_theme_change() {
        let code = "def greet():\n    return '日本'  # greeting";
        let block = CodeBlock::from_code(code, Some("Py"));
        for (theme, _) in crate::ui::theme::THEMES {
            let palette = Palette::resolve(theme, WindowAppearance::Dark);
            let runs = highlight(&block, palette);
            let color = |token: &str| {
                let start = code.find(token).unwrap();
                runs.iter()
                    .find(|(range, _)| range.contains(&start))
                    .and_then(|(_, style)| style.color)
                    .unwrap()
            };
            assert_ne!(color("def"), color("日本"));
            assert_eq!(color("日本"), palette.success);
            assert_ne!(color("# greeting"), color("def"));
        }
    }

    #[test]
    fn highlights_partial_and_completed_jsx_with_the_same_parser() {
        let palette = Palette::resolve("mocha", WindowAppearance::Dark);
        for code in ["const el = <div>", "const el = <div>Hello</div>;"] {
            let block = CodeBlock::from_code(code, Some("jsx"));
            let runs = highlight(&block, palette);
            let tag = code.find("div").unwrap();
            assert!(
                runs.iter()
                    .any(|(range, style)| range.contains(&tag) && style.color.is_some())
            );
        }
    }

    #[test]
    fn leaves_untyped_and_unknown_fences_plain() {
        let palette = Palette::resolve("mocha", WindowAppearance::Dark);
        for tag in [None, Some("text"), Some("not-a-language")] {
            let block = CodeBlock::from_code("let x = 42;", tag);
            assert!(highlight(&block, palette).is_empty());
        }
    }
}
