//! Embedded typography and cached system monospace discovery.

use std::borrow::Cow;
use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::sync::OnceLock;

use gpui::{App, SharedString, px};

const DEFAULT_MONO: &str = crate::services::terminal_font::DEFAULT_FAMILY;

static INSTALLED_NAMES: OnceLock<HashSet<String>> = OnceLock::new();
static MONO_FAMILIES: OnceLock<Vec<SharedString>> = OnceLock::new();

pub(crate) fn initialize(cx: &App) -> PathBuf {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!(
            "../assets/embedded-fonts/DMSans-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!("../assets/embedded-fonts/DMSans-Medium.ttf")),
        Cow::Borrowed(include_bytes!(
            "../assets/embedded-fonts/DMSans-SemiBold.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/embedded-fonts/InstrumentSerif-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/embedded-fonts/IBMPlexMono-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/embedded-fonts/IBMPlexMono-Medium.ttf"
        )),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("Zeod design fonts could not be registered: {error}");
    }
    settings_path()
}

pub(crate) fn mono() -> SharedString {
    // Legacy font overrides must not replace the supplied design faces.
    SharedString::new_static(DEFAULT_MONO)
}

/// Name fragments that make a family worth probing; the width check decides.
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

fn installed_font_names(cx: &App) -> &'static HashSet<String> {
    INSTALLED_NAMES.get_or_init(|| cx.text_system().all_font_names().into_iter().collect())
}

/// The bundled face first, then installed families that keep a fixed cell width.
/// Cached once per process so opening Settings is instant.
pub(crate) fn terminal_families(cx: &App) -> Vec<SharedString> {
    MONO_FAMILIES
        .get_or_init(|| discover_terminal_families(cx))
        .clone()
}

fn discover_terminal_families(cx: &App) -> Vec<SharedString> {
    let system = cx.text_system();
    let mut names: Vec<&String> = installed_font_names(cx).iter().collect();
    names.sort_unstable();
    let mut families: Vec<SharedString> = vec![SharedString::new_static(DEFAULT_MONO)];
    let probe = px(100.0);
    for name in names {
        if name.starts_with('.') || name == DEFAULT_MONO {
            continue;
        }
        let lower = name.to_lowercase();
        if !FIXED_PITCH_HINTS.iter().any(|hint| lower.contains(hint)) {
            continue;
        }
        // A grid needs equal advances; compare the narrowest and widest common glyphs.
        let id = system.resolve_font(&gpui::font(name.clone()));
        let fixed = match (
            system.advance(id, probe, 'i'),
            system.advance(id, probe, 'M'),
        ) {
            (Ok(narrow), Ok(wide)) => f32::from(narrow.width - wide.width).abs() < 0.5,
            _ => false,
        };
        if fixed {
            families.push(name.clone().into());
        }
    }
    families
}

/// Whether the platform still offers this family, so a missing font never reaches the grid.
pub(crate) fn is_installed(cx: &App, family: &str) -> bool {
    family == DEFAULT_MONO || installed_font_names(cx).contains(family)
}

fn settings_path() -> PathBuf {
    if let Some(path) = env::var_os("ZEOD_SETTINGS_PATH") {
        return PathBuf::from(path);
    }
    if let Some(root) = env::var_os("APPDATA") {
        return PathBuf::from(root).join("Zeod").join("settings.json");
    }
    if let Some(root) = env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(root).join("zeod").join("settings.json");
    }
    if let Some(root) = env::var_os("HOME") {
        return PathBuf::from(root)
            .join(".config")
            .join("zeod")
            .join("settings.json");
    }
    PathBuf::from("settings.json")
}
