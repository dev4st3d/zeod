//! Syntax colors for code surfaces. Hues follow the muted ANSI palettes so code
//! reads the same in the editor, the diff view, and terminal output.

use std::sync::LazyLock;

use gpui::{Rgba, rgba};
use gpui_component::highlighter::{SyntaxColors, ThemeStyle};
use serde_json::json;

use super::{Appearance, appearance};

struct Syntax {
    keyword: u32,
    function: u32,
    type_name: u32,
    string: u32,
    number: u32,
    property: u32,
    /// Operators, escapes, and list markers.
    marker: u32,
    tag: u32,
}

// Keyword, function, and tag are a step lighter than their ANSI counterparts
// so they stay at 4.5:1 on Stone's lifted, tinted diff rows.
const DARK: Syntax = Syntax {
    keyword: 0xd2b2e6ff,
    function: 0x9cc0f0ff,
    type_name: 0xd9bf83ff,
    string: 0x9dc88fff,
    number: 0xe0b07aff,
    property: 0xb0caffff,
    marker: 0x89c8caff,
    tag: 0xfaa497ff,
};

const LIGHT: Syntax = Syntax {
    keyword: 0x854080ff,
    function: 0x315ea3ff,
    type_name: 0x765b00ff,
    string: 0x2f6843ff,
    number: 0x8a541cff,
    property: 0x395f9bff,
    marker: 0x226d70ff,
    tag: 0x9e3238ff,
};

#[derive(Clone, Copy)]
enum Emphasis {
    Plain,
    Italic,
    Bold,
}

/// `ThemeStyle` keeps its fields private, so styles are built once via serde
/// and cached per appearance.
fn style(color: Rgba, emphasis: Emphasis) -> Option<ThemeStyle> {
    let mut style = json!({ "color": color });
    match emphasis {
        Emphasis::Plain => {}
        Emphasis::Italic => style["font_style"] = json!("italic"),
        Emphasis::Bold => style["font_weight"] = json!(700),
    }
    serde_json::from_value(style).ok()
}

fn base_syntax(syntax: &Syntax) -> SyntaxColors {
    let keyword = style(rgba(syntax.keyword), Emphasis::Plain);
    let function = style(rgba(syntax.function), Emphasis::Plain);
    let type_name = style(rgba(syntax.type_name), Emphasis::Plain);
    let string = style(rgba(syntax.string), Emphasis::Plain);
    let number = style(rgba(syntax.number), Emphasis::Plain);
    let property = style(rgba(syntax.property), Emphasis::Plain);
    let marker = style(rgba(syntax.marker), Emphasis::Plain);
    let tag = style(rgba(syntax.tag), Emphasis::Plain);
    SyntaxColors {
        keyword,
        preproc: keyword,
        function,
        link_text: function,
        type_: type_name,
        constructor: type_name,
        enum_: type_name,
        variant: type_name,
        attribute: type_name,
        label: type_name,
        string,
        text_literal: string,
        number,
        boolean: number,
        constant: number,
        string_special_symbol: number,
        property,
        operator: marker,
        string_escape: marker,
        string_regex: marker,
        string_special: marker,
        punctuation_special: marker,
        punctuation_list_marker: marker,
        link_uri: marker,
        tag,
        variable_special: tag,
        title: style(rgba(syntax.function), Emphasis::Bold),
        emphasis: style(rgba(syntax.string), Emphasis::Italic),
        emphasis_strong: style(rgba(syntax.string), Emphasis::Bold),
        ..SyntaxColors::default()
    }
}

static SYNTAX_BY_APPEARANCE: LazyLock<[SyntaxColors; 11]> = LazyLock::new(|| {
    let dark_base = base_syntax(&DARK);
    let light_base = base_syntax(&LIGHT);
    Appearance::ALL.map(|appearance| {
        let mut colors = if appearance.is_dark() {
            dark_base.clone()
        } else {
            light_base.clone()
        };
        let comment = style(rgba(appearance.palette().ash), Emphasis::Italic);
        colors.comment = comment;
        colors.comment_doc = comment;
        colors.tag_doctype = comment;
        colors
    })
});

/// Colors for the active appearance. Roles left unset (variables, punctuation)
/// keep the surrounding text color.
pub(crate) fn colors() -> SyntaxColors {
    SYNTAX_BY_APPEARANCE[appearance().index()].clone()
}
