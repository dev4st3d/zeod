//! Syntax colors for code surfaces. Hues follow the muted ANSI palettes so code
//! reads the same in the editor, the diff view, and terminal output.

use std::sync::OnceLock;

use gpui::{Rgba, rgba};
use gpui_component::highlighter::{SyntaxColors, ThemeStyle};
use serde_json::json;

use super::appearance;

// [keyword, function, type_name, string, number, property, marker, tag]
const DARK: [u32; 8] = [
    0xd2b2e6ff, 0x9cc0f0ff, 0xd9bf83ff, 0x9dc88fff, 0xe0b07aff, 0xb0caffff, 0x89c8caff, 0xfaa497ff,
];
const LIGHT: [u32; 8] = [
    0x854080ff, 0x315ea3ff, 0x765b00ff, 0x2f6843ff, 0x8a541cff, 0x395f9bff, 0x226d70ff, 0x9e3238ff,
];

/// `ThemeStyle` keeps its fields private, so styles are built once via serde and cached.
fn style(color: Rgba, italic: bool, bold: bool) -> Option<ThemeStyle> {
    let value = if italic {
        json!({ "color": color, "font_style": "italic" })
    } else if bold {
        json!({ "color": color, "font_weight": 700 })
    } else {
        json!({ "color": color })
    };
    serde_json::from_value(value).ok()
}

fn base_syntax(s: &[u32; 8]) -> SyntaxColors {
    let [kw, fn_, ty, str_, num, prop, mk, tag] = s.map(|c| style(rgba(c), false, false));
    SyntaxColors {
        keyword: kw,
        preproc: kw,
        function: fn_,
        link_text: fn_,
        type_: ty,
        constructor: ty,
        enum_: ty,
        variant: ty,
        attribute: ty,
        label: ty,
        string: str_,
        text_literal: str_,
        number: num,
        boolean: num,
        constant: num,
        string_special_symbol: num,
        property: prop,
        operator: mk,
        string_escape: mk,
        string_regex: mk,
        string_special: mk,
        punctuation_special: mk,
        punctuation_list_marker: mk,
        link_uri: mk,
        tag,
        variable_special: tag,
        title: style(rgba(s[1]), false, true),
        emphasis: style(rgba(s[3]), true, false),
        emphasis_strong: style(rgba(s[3]), false, true),
        ..SyntaxColors::default()
    }
}

static DARK_BASE: OnceLock<SyntaxColors> = OnceLock::new();
static LIGHT_BASE: OnceLock<SyntaxColors> = OnceLock::new();
static BY_APPEARANCE: [OnceLock<SyntaxColors>; 11] = [const { OnceLock::new() }; 11];

/// Colors for the active appearance. Built lazily per used appearance.
pub(crate) fn colors() -> SyntaxColors {
    let active = appearance();
    BY_APPEARANCE[active.index()]
        .get_or_init(|| {
            let mut colors = if active.is_dark() {
                DARK_BASE.get_or_init(|| base_syntax(&DARK)).clone()
            } else {
                LIGHT_BASE.get_or_init(|| base_syntax(&LIGHT)).clone()
            };
            let comment = style(super::ash(), true, false);
            colors.comment = comment;
            colors.comment_doc = comment;
            colors.tag_doctype = comment;
            colors
        })
        .clone()
}
