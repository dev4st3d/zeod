//! Rebindable shortcuts: stable identifiers, defaults, validation, and saved overrides.
//!
//! Bindings are GPUI keystroke strings. Connecting them to actions lives in
//! `views::shortcuts`, so this module stays free of view and action types.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gpui::{App, Global, Keystroke, SharedString};
use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};

static DEFAULT_KEYMAP: LazyLock<Keymap> = LazyLock::new(Keymap::default);

struct DefaultBindings {
    keystrokes: [Vec<Keystroke>; Shortcut::COUNT],
    hints: [SharedString; Shortcut::COUNT],
}

static DEFAULTS: LazyLock<DefaultBindings> = LazyLock::new(|| {
    let keystrokes = Shortcut::ALL.map(|shortcut| {
        shortcut
            .defaults()
            .iter()
            .filter_map(|source| Keystroke::parse(source).ok())
            .collect::<Vec<_>>()
    });
    let hints = std::array::from_fn(|i| SharedString::from(format_hint(&keystrokes[i])));
    DefaultBindings { keystrokes, hints }
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Shortcut {
    AddProject,
    NewTerminal,
    CloseTerminal,
    NextTerminal,
    PreviousTerminal,
    NextProject,
    PreviousProject,
    ToggleProjects,
    FocusProjects,
    OpenSettings,
    SaveFile,
    TerminalCopy,
    TerminalPaste,
    TerminalSelectAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutGroup {
    Workbench,
    Editor,
    Terminal,
}

impl ShortcutGroup {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Workbench => "Workbench",
            Self::Editor => "Editor",
            Self::Terminal => "Terminal",
        }
    }
}

struct ShortcutSpec {
    id: &'static str,
    label: &'static str,
    group: ShortcutGroup,
    defaults: &'static [&'static str],
}

const SPECS: [ShortcutSpec; Shortcut::COUNT] = {
    use ShortcutGroup::*;
    [
        ShortcutSpec {
            id: "add-project",
            label: "Open project folder",
            group: Workbench,
            defaults: &["ctrl-shift-o"],
        },
        ShortcutSpec {
            id: "new-terminal",
            label: "New terminal",
            group: Workbench,
            defaults: &["ctrl-shift-t", "ctrl-`"],
        },
        ShortcutSpec {
            id: "close-terminal",
            label: "Close terminal tab",
            group: Workbench,
            defaults: &["ctrl-shift-w"],
        },
        ShortcutSpec {
            id: "next-terminal",
            label: "Next terminal tab",
            group: Workbench,
            defaults: &["ctrl-tab"],
        },
        ShortcutSpec {
            id: "previous-terminal",
            label: "Previous terminal tab",
            group: Workbench,
            defaults: &["ctrl-shift-tab"],
        },
        ShortcutSpec {
            id: "next-project",
            label: "Next project",
            group: Workbench,
            defaults: &["ctrl-alt-down"],
        },
        ShortcutSpec {
            id: "previous-project",
            label: "Previous project",
            group: Workbench,
            defaults: &["ctrl-alt-up"],
        },
        ShortcutSpec {
            id: "toggle-projects",
            label: "Show or hide sidebar",
            group: Workbench,
            defaults: &["ctrl-shift-b"],
        },
        ShortcutSpec {
            id: "focus-projects",
            label: "Focus sidebar",
            group: Workbench,
            defaults: &["f6"],
        },
        ShortcutSpec {
            id: "open-settings",
            label: "Open settings",
            group: Workbench,
            defaults: &["ctrl-,"],
        },
        ShortcutSpec {
            id: "save-file",
            label: "Save file",
            group: Editor,
            defaults: &["ctrl-s"],
        },
        ShortcutSpec {
            id: "terminal-copy",
            label: "Copy selection",
            group: Terminal,
            defaults: &["ctrl-shift-c"],
        },
        ShortcutSpec {
            id: "terminal-paste",
            label: "Paste",
            group: Terminal,
            defaults: &["ctrl-shift-v"],
        },
        ShortcutSpec {
            id: "terminal-select-all",
            label: "Select all output",
            group: Terminal,
            defaults: &["ctrl-shift-a"],
        },
    ]
};

impl Shortcut {
    const COUNT: usize = 14;

    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::AddProject,
        Self::NewTerminal,
        Self::CloseTerminal,
        Self::NextTerminal,
        Self::PreviousTerminal,
        Self::NextProject,
        Self::PreviousProject,
        Self::ToggleProjects,
        Self::FocusProjects,
        Self::OpenSettings,
        Self::SaveFile,
        Self::TerminalCopy,
        Self::TerminalPaste,
        Self::TerminalSelectAll,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    pub(crate) const fn id(self) -> &'static str {
        SPECS[self.index()].id
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }

    pub(crate) const fn label(self) -> &'static str {
        SPECS[self.index()].label
    }

    pub(crate) const fn group(self) -> ShortcutGroup {
        SPECS[self.index()].group
    }

    pub(crate) const fn defaults(self) -> &'static [&'static str] {
        SPECS[self.index()].defaults
    }

    pub(crate) fn default_hint(self) -> SharedString {
        DEFAULTS.hints[self.index()].clone()
    }
}

/// Why a keystroke cannot be assigned. Messages are user-facing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    Reserved(&'static str),
    NeedsModifier,
    Taken(Shortcut),
}

impl Rejection {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Reserved(reason) => reason.to_owned(),
            Self::NeedsModifier => "Include Ctrl, Alt, or Win, or use a function key.".to_owned(),
            Self::Taken(other) => {
                format!(
                    "Already used by “{}”. Change that shortcut first.",
                    other.label()
                )
            }
        }
    }
}

/// Overrides on top of built-in defaults. Flat fixed-slot storage gives O(1)
/// cache-friendly hot-path matching and allocation-free hint lookups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Keymap {
    overrides: [Option<(Keystroke, SharedString)>; Shortcut::COUNT],
}

impl Global for Keymap {}

impl Keymap {
    pub(crate) fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_KEYMAP)
    }

    pub(crate) fn bindings(&self, shortcut: Shortcut) -> &[Keystroke] {
        match &self.overrides[shortcut.index()] {
            Some((keystroke, _)) => std::slice::from_ref(keystroke),
            None => &DEFAULTS.keystrokes[shortcut.index()],
        }
    }

    pub(crate) fn is_customized(&self, shortcut: Shortcut) -> bool {
        self.overrides[shortcut.index()].is_some()
    }

    pub(crate) fn has_customizations(&self) -> bool {
        self.overrides.iter().any(Option::is_some)
    }

    pub(crate) fn matches(&self, shortcut: Shortcut, keystroke: &Keystroke) -> bool {
        self.bindings(shortcut)
            .iter()
            .any(|binding| same_chord(binding, keystroke))
    }

    pub(crate) fn terminal_shortcut(&self, keystroke: &Keystroke) -> Option<Shortcut> {
        [
            Shortcut::TerminalSelectAll,
            Shortcut::TerminalCopy,
            Shortcut::TerminalPaste,
        ]
        .into_iter()
        .find(|&s| self.matches(s, keystroke))
    }

    pub(crate) fn matches_workbench_shortcut(&self, keystroke: &Keystroke) -> bool {
        Shortcut::ALL
            .iter()
            .any(|&s| s.group() == ShortcutGroup::Workbench && self.matches(s, keystroke))
    }

    /// Text for tooltips, for example "Ctrl+Shift+T or Ctrl+`".
    pub(crate) fn hint(&self, shortcut: Shortcut) -> SharedString {
        self.overrides[shortcut.index()]
            .as_ref()
            .map(|(_, hint)| hint.clone())
            .unwrap_or_else(|| DEFAULTS.hints[shortcut.index()].clone())
    }

    pub(crate) fn check(&self, shortcut: Shortcut, keystroke: &Keystroke) -> Result<(), Rejection> {
        standalone(shortcut, keystroke)?;
        match self.conflict(shortcut, keystroke) {
            Some(other) => Err(Rejection::Taken(other)),
            None => Ok(()),
        }
    }

    pub(crate) fn assign(
        &mut self,
        shortcut: Shortcut,
        keystroke: &Keystroke,
    ) -> Result<(), Rejection> {
        self.check(shortcut, keystroke)?;
        let defaults = &DEFAULTS.keystrokes[shortcut.index()];
        if defaults.len() == 1 && same_chord(&defaults[0], keystroke) {
            self.overrides[shortcut.index()] = None;
        } else {
            let clean = normalized(keystroke);
            let hint = SharedString::from(display(&clean));
            self.overrides[shortcut.index()] = Some((clean, hint));
        }
        Ok(())
    }

    pub(crate) fn reset(&mut self, shortcut: Shortcut) {
        self.overrides[shortcut.index()] = None;
    }

    pub(crate) fn reset_all(&mut self) {
        self.overrides = Default::default();
    }

    fn conflict(&self, shortcut: Shortcut, keystroke: &Keystroke) -> Option<Shortcut> {
        Shortcut::ALL
            .into_iter()
            .find(|&other| other != shortcut && self.matches(other, keystroke))
    }

    fn from_overrides(entries: Vec<(Shortcut, Keystroke)>) -> Result<Self, Rejection> {
        let mut keymap = Self::default();
        for (shortcut, keystroke) in entries {
            standalone(shortcut, &keystroke)?;
            let hint = SharedString::from(display(&keystroke));
            keymap.overrides[shortcut.index()] = Some((keystroke, hint));
        }
        for shortcut in Shortcut::ALL {
            if let Some((keystroke, _)) = &keymap.overrides[shortcut.index()]
                && let Some(other) = keymap.conflict(shortcut, keystroke)
            {
                return Err(Rejection::Taken(other));
            }
        }
        Ok(keymap)
    }
}

pub(crate) fn same_chord(left: &Keystroke, right: &Keystroke) -> bool {
    left.modifiers == right.modifiers && left.key == right.key
}

fn normalized(keystroke: &Keystroke) -> Keystroke {
    Keystroke {
        modifiers: keystroke.modifiers,
        key: keystroke.key.clone(),
        key_char: None,
    }
}

pub(crate) fn is_modifier_key(key: &str) -> bool {
    matches!(key, "shift" | "control" | "alt" | "platform" | "function")
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

fn standalone(shortcut: Shortcut, keystroke: &Keystroke) -> Result<(), Rejection> {
    let m = keystroke.modifiers;
    let key = keystroke.key.as_str();
    let no_cmd = !m.control && !m.alt && !m.platform;
    if key.is_empty() {
        return Err(Rejection::Reserved(
            "Choose a key to go with the modifiers.",
        ));
    }
    if key == "escape" {
        return Err(Rejection::Reserved("Escape cancels and closes dialogs."));
    }
    if key == "tab" && no_cmd {
        return Err(Rejection::Reserved(
            "Tab and Shift+Tab can't be used for shortcuts.",
        ));
    }
    if key == "f6" && m.shift && no_cmd {
        return Err(Rejection::Reserved("Shift+F6 moves focus backward."));
    }
    if key == "f4" && m.alt && !m.control && !m.shift {
        return Err(Rejection::Reserved("Alt+F4 closes the window."));
    }
    let ctrl_only = m.control && !m.alt && !m.shift && !m.platform;
    if ctrl_only && key == "[" {
        return Err(Rejection::Reserved("Ctrl+[ sends Escape in terminals."));
    }
    if ctrl_only && key.len() == 1 && key.as_bytes()[0].is_ascii_lowercase() {
        let editing = matches!(key, "a" | "c" | "v" | "x" | "y" | "z");
        if shortcut != Shortcut::SaveFile || editing {
            return Err(Rejection::Reserved(
                "Ctrl+letter is reserved for terminal programs and text editing. Add Shift or Alt.",
            ));
        }
    }
    if is_modifier_key(key) || (no_cmd && !is_function_key(key)) {
        return Err(Rejection::NeedsModifier);
    }
    Ok(())
}

fn format_hint(bindings: &[Keystroke]) -> String {
    bindings
        .iter()
        .map(display)
        .collect::<Vec<_>>()
        .join(" or ")
}

/// Readable chord, for example "Ctrl+Shift+T".
pub(crate) fn display(keystroke: &Keystroke) -> String {
    let mut out = String::with_capacity(16);
    if keystroke.modifiers.control {
        out.push_str("Ctrl+");
    }
    if keystroke.modifiers.alt {
        out.push_str("Alt+");
    }
    if keystroke.modifiers.shift {
        out.push_str("Shift+");
    }
    if keystroke.modifiers.platform {
        out.push_str("Win+");
    }
    match keystroke.key.as_str() {
        "pageup" => out.push_str("Page Up"),
        "pagedown" => out.push_str("Page Down"),
        "escape" => out.push_str("Esc"),
        key => {
            let mut chars = key.chars();
            if let Some(first) = chars.next() {
                for ch in first.to_uppercase() {
                    out.push(ch);
                }
                out.push_str(chars.as_str());
            }
        }
    }
    out
}

#[derive(Deserialize, Serialize)]
struct StoredKeymap {
    shortcuts: BTreeMap<String, String>,
}

pub(crate) fn load(path: &Path) -> io::Result<Keymap> {
    let Some(stored) =
        load_versioned_json::<StoredKeymap>(path, 1, "Unsupported keybindings version")?
    else {
        return Ok(Keymap::default());
    };
    let mut entries = Vec::with_capacity(stored.shortcuts.len());
    for (id, source) in stored.shortcuts {
        // Ignore removed shortcut IDs from older configs so existing bindings still load.
        if id == "toggle-checklist" {
            continue;
        }
        let shortcut = Shortcut::from_id(&id).ok_or_else(|| invalid_data("Unknown shortcut"))?;
        let keystroke = Keystroke::parse(&source).map_err(invalid_data)?;
        entries.push((shortcut, normalized(&keystroke)));
    }
    Keymap::from_overrides(entries).map_err(|r| invalid_data(r.message()))
}

pub(crate) fn save(path: &Path, keymap: &Keymap) -> io::Result<()> {
    let shortcuts = Shortcut::ALL
        .into_iter()
        .filter_map(|s| {
            keymap.overrides[s.index()]
                .as_ref()
                .map(|(k, _)| (s.id().to_owned(), k.unparse()))
        })
        .collect();
    save_versioned_json(path, 1, &StoredKeymap { shortcuts })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;
    use std::fs;

    fn key(source: &str) -> Keystroke {
        Keystroke::parse(source).unwrap()
    }

    #[test]
    fn defaults_parse_are_valid_and_never_collide() {
        let keymap = Keymap::default();
        let mut seen = Vec::new();
        for (i, shortcut) in Shortcut::ALL.into_iter().enumerate() {
            assert_eq!(Shortcut::from_id(shortcut.id()), Some(shortcut));
            assert!(!shortcut.defaults().is_empty(), "{shortcut:?}");
            assert!(!Shortcut::ALL[..i].iter().any(|s| s.id() == shortcut.id()));
            for source in shortcut.defaults() {
                let ks = key(source);
                assert_eq!(keymap.conflict(shortcut, &ks), None, "{source}");
                assert!(!seen.iter().any(|k| same_chord(k, &ks)), "{source}");
                seen.push(ks);
            }
        }
    }

    #[test]
    fn display_uses_readable_names() {
        for (src, expected) in [
            ("ctrl-shift-t", "Ctrl+Shift+T"),
            ("ctrl-`", "Ctrl+`"),
            ("ctrl-alt-down", "Ctrl+Alt+Down"),
            ("f6", "F6"),
            ("ctrl-pagedown", "Ctrl+Page Down"),
        ] {
            assert_eq!(display(&key(src)), expected);
        }
        assert_eq!(
            Keymap::default().hint(Shortcut::NewTerminal),
            "Ctrl+Shift+T or Ctrl+`"
        );
    }

    #[test]
    fn assignment_rejects_reserved_bare_and_taken_keystrokes() {
        let mut keymap = Keymap::default();
        let target = Shortcut::NewTerminal;
        for (src, expected) in [
            ("escape", Rejection::Reserved("")),
            ("shift-f6", Rejection::Reserved("")),
            ("alt-f4", Rejection::Reserved("")),
            ("ctrl-[", Rejection::Reserved("")),
            ("ctrl-c", Rejection::Reserved("")),
            ("ctrl-k", Rejection::Reserved("")),
            ("shift-t", Rejection::NeedsModifier),
            ("t", Rejection::NeedsModifier),
            ("shift", Rejection::NeedsModifier),
            ("ctrl-shift-w", Rejection::Taken(Shortcut::CloseTerminal)),
            ("ctrl-shift-c", Rejection::Taken(Shortcut::TerminalCopy)),
            ("f6", Rejection::Taken(Shortcut::FocusProjects)),
        ] {
            match (keymap.assign(target, &key(src)), expected) {
                (Err(Rejection::Reserved(_)), Rejection::Reserved(_)) => {}
                (result, expected) => assert_eq!(result, Err(expected), "{src}"),
            }
        }
        assert!(!keymap.has_customizations());
        for src in ["ctrl-alt-n", "ctrl-alt-n", "f9", "alt-shift-f4"] {
            keymap.assign(target, &key(src)).unwrap();
        }
    }

    #[test]
    fn save_allows_control_letters_but_not_editing_chords() {
        let mut keymap = Keymap::default();
        keymap.assign(Shortcut::SaveFile, &key("ctrl-k")).unwrap();
        assert!(matches!(
            keymap.check(Shortcut::SaveFile, &key("ctrl-v")),
            Err(Rejection::Reserved(_))
        ));
    }

    #[test]
    fn assignment_frees_old_chords_and_reset_restores_every_default() {
        let mut keymap = Keymap::default();
        keymap
            .assign(Shortcut::NewTerminal, &key("ctrl-alt-n"))
            .unwrap();
        assert!(keymap.is_customized(Shortcut::NewTerminal));
        assert_eq!(keymap.hint(Shortcut::NewTerminal), "Ctrl+Alt+N");
        keymap
            .assign(Shortcut::CloseTerminal, &key("ctrl-shift-t"))
            .unwrap();
        assert!(!keymap.matches(Shortcut::NewTerminal, &key("ctrl-`")));
        keymap.reset(Shortcut::NewTerminal);
        assert!(keymap.matches(Shortcut::NewTerminal, &key("ctrl-`")));
        assert_eq!(
            keymap.check(Shortcut::NewTerminal, &key("ctrl-shift-t")),
            Err(Rejection::Taken(Shortcut::CloseTerminal))
        );
        keymap.reset_all();
        assert!(!keymap.has_customizations());
    }

    #[test]
    fn assigning_the_sole_default_drops_the_override() {
        let mut keymap = Keymap::default();
        keymap
            .assign(Shortcut::ToggleProjects, &key("ctrl-alt-b"))
            .unwrap();
        keymap
            .assign(Shortcut::ToggleProjects, &key("ctrl-shift-b"))
            .unwrap();
        assert!(!keymap.is_customized(Shortcut::ToggleProjects));
    }

    #[test]
    fn terminal_shortcuts_match_by_modifiers_and_key_only() {
        let mut keymap = Keymap::default();
        let typed = Keystroke {
            key_char: Some("C".into()),
            ..key("ctrl-shift-c")
        };
        assert_eq!(
            keymap.terminal_shortcut(&typed),
            Some(Shortcut::TerminalCopy)
        );
        assert_eq!(keymap.terminal_shortcut(&key("ctrl-c")), None);
        keymap
            .assign(Shortcut::TerminalCopy, &key("ctrl-alt-c"))
            .unwrap();
        assert_eq!(keymap.terminal_shortcut(&typed), None);
        assert_eq!(
            keymap.terminal_shortcut(&key("ctrl-alt-c")),
            Some(Shortcut::TerminalCopy)
        );
    }

    #[test]
    fn preferences_roundtrip_including_a_swap_of_two_defaults() {
        let root = TestDir::new("keymap");
        let path = root.join("keybindings.json");
        assert_eq!(load(&path).unwrap(), Keymap::default());
        let mut keymap = Keymap::default();
        keymap
            .assign(Shortcut::CloseTerminal, &key("ctrl-alt-w"))
            .unwrap();
        keymap
            .assign(Shortcut::AddProject, &key("ctrl-shift-w"))
            .unwrap();
        save(&path, &keymap).unwrap();
        assert_eq!(load(&path).unwrap(), keymap);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""add-project": "ctrl-shift-w""#), "{text}");
        assert!(text.ends_with("}\n"));
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn removed_toggle_checklist_override_is_ignored_on_load() {
        let root = TestDir::new("keymap-legacy");
        let path = root.join("keybindings.json");
        fs::write(
            &path,
            br#"{"version":1,"shortcuts":{"toggle-checklist":"ctrl-alt-l","add-project":"ctrl-alt-o"}}"#,
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(loaded.matches(Shortcut::AddProject, &key("ctrl-alt-o")));
    }

    #[test]
    fn corrupt_unknown_conflicting_and_future_preferences_are_preserved() {
        let root = TestDir::new("keymap");
        let path = root.join("keybindings.json");
        for bytes in [
            b"invalid json".as_slice(),
            br#"{"version":2,"shortcuts":{}}"#.as_slice(),
            br#"{"version":1,"shortcuts":{"teleport":"ctrl-alt-t"}}"#.as_slice(),
            br#"{"version":1,"shortcuts":{"new-terminal":"ctrl-"}}"#.as_slice(),
            br#"{"version":1,"shortcuts":{"new-terminal":"escape"}}"#.as_slice(),
            br#"{"version":1,"shortcuts":{"new-terminal":"ctrl-shift-w"}}"#.as_slice(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
}
