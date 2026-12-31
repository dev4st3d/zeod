//! Embedded typography and cached system monospace discovery.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::OnceLock;

use gpui::{App, SharedString, px};

const DEFAULT_MONO: &str = crate::services::terminal_font::DEFAULT_FAMILY;

static INSTALLED_NAMES: OnceLock<HashSet<String>> = OnceLock::new();
static MONO_FAMILIES: OnceLock<Vec<SharedString>> = OnceLock::new();

pub(crate) fn initialize(cx: &App) {
    let fonts: Vec<Cow<'static, [u8]>> = [
        include_bytes!("../assets/embedded-fonts/DMSans-Regular.ttf").as_slice(),
        include_bytes!("../assets/embedded-fonts/DMSans-Medium.ttf").as_slice(),
        include_bytes!("../assets/embedded-fonts/DMSans-SemiBold.ttf").as_slice(),
        include_bytes!("../assets/embedded-fonts/InstrumentSerif-Regular.ttf").as_slice(),
        include_bytes!("../assets/embedded-fonts/IBMPlexMono-Regular.ttf").as_slice(),
        include_bytes!("../assets/embedded-fonts/IBMPlexMono-Medium.ttf").as_slice(),
    ]
    .into_iter()
    .map(Cow::Borrowed)
    .collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("Zeod design fonts could not be registered: {error}");
    }
}

pub(crate) fn mono() -> SharedString {
    SharedString::new_static(DEFAULT_MONO)
}

const FIXED_PITCH_HINTS: [&str; 25] = [
    "mono",
    "code",
    "consol",
    "courier",
    "terminal",
    "typewriter",
    "fixed",
    "menlo",
    "monaco",
    "hack",
    "iosevka",
    "meslo",
    "terminus",
    "pragmata",
    "fantasque",
    "agave",
    "anonymous",
    "fira",
    "jetbrains",
    "cascadia",
    "victor",
    "maple",
    "berkeley",
    "inconsolata",
    "lilex",
];

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn installed_font_names(cx: &App) -> &'static HashSet<String> {
    INSTALLED_NAMES.get_or_init(|| cx.text_system().all_font_names().into_iter().collect())
}

pub(crate) fn agent_families(cx: &App) -> &'static [SharedString] {
    use crate::services::terminal_font::AGENT_FAMILY;
    static FAMILIES: OnceLock<Vec<SharedString>> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut names = vec![SharedString::new_static(AGENT_FAMILY), mono()];
        names.extend(
            installed_font_names(cx)
                .iter()
                .filter(|name| {
                    !name.starts_with(['.', '@'])
                        && !name.is_empty()
                        && name.as_str() != AGENT_FAMILY
                        && name.as_str() != DEFAULT_MONO
                })
                .cloned()
                .map(SharedString::from),
        );
        names[2..].sort_unstable();
        names
    })
}

/// The bundled face first, then installed families that keep a fixed cell width.
pub(crate) fn terminal_families(cx: &App) -> &'static [SharedString] {
    MONO_FAMILIES.get_or_init(|| discover_terminal_families(cx))
}

fn discover_terminal_families(cx: &App) -> Vec<SharedString> {
    let system = cx.text_system();
    let mut names: Vec<&String> = installed_font_names(cx)
        .iter()
        .filter(|name| {
            !name.starts_with('.')
                && name.as_str() != DEFAULT_MONO
                && FIXED_PITCH_HINTS.iter().any(|h| contains_ascii_ci(name, h))
        })
        .collect();
    names.sort_unstable();
    let mut families = Vec::with_capacity(names.len() + 1);
    families.push(SharedString::new_static(DEFAULT_MONO));
    let probe = px(100.0);
    for name in names {
        let id = system.resolve_font(&gpui::font(name.clone()));
        if let (Ok(narrow), Ok(wide)) = (
            system.advance(id, probe, 'i'),
            system.advance(id, probe, 'M'),
        ) && f32::from(narrow.width - wide.width).abs() < 0.5
        {
            families.push(name.clone().into());
        }
    }
    families
}

pub(crate) fn is_installed(cx: &App, family: &str) -> bool {
    family == DEFAULT_MONO || installed_font_names(cx).contains(family)
}
