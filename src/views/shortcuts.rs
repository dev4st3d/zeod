//! Connects configurable shortcuts to GPUI actions and rebinds them while the app runs.
//!
//! GPUI appends `NoAction` for vacated chords first, then new chords in one batch
//! so swapping two shortcuts works cleanly.

use gpui::{App, KeyBinding, Keystroke, NoAction};

use super::file_editor::SaveFile;
use super::terminal_manager::{
    AddProject, CloseTerminal, FocusProjects, NewTerminal, NextProject, NextTerminal, OpenSettings,
    PreviousProject, PreviousTerminal, ToggleChecklist, ToggleProjects,
};
use crate::services::keymap::{Keymap, Shortcut, ShortcutGroup, same_chord};

fn context(shortcut: Shortcut) -> Option<&'static str> {
    match shortcut.group() {
        ShortcutGroup::Workbench => Some("TerminalManager"),
        ShortcutGroup::Editor => Some("FileEditor"),
        ShortcutGroup::Terminal => None,
    }
}

fn binding(shortcut: Shortcut, chord: &str) -> Option<KeyBinding> {
    let ctx = Some(context(shortcut)?);
    macro_rules! kb {
        ($action:expr) => {
            KeyBinding::new(chord, $action, ctx)
        };
    }
    Some(match shortcut {
        Shortcut::AddProject => kb!(AddProject),
        Shortcut::NewTerminal => kb!(NewTerminal),
        Shortcut::CloseTerminal => kb!(CloseTerminal),
        Shortcut::NextTerminal => kb!(NextTerminal),
        Shortcut::PreviousTerminal => kb!(PreviousTerminal),
        Shortcut::NextProject => kb!(NextProject),
        Shortcut::PreviousProject => kb!(PreviousProject),
        Shortcut::ToggleProjects => kb!(ToggleProjects),
        Shortcut::ToggleChecklist => kb!(ToggleChecklist),
        Shortcut::FocusProjects => kb!(FocusProjects),
        Shortcut::OpenSettings => kb!(OpenSettings),
        Shortcut::SaveFile => kb!(SaveFile),
        Shortcut::TerminalCopy | Shortcut::TerminalPaste | Shortcut::TerminalSelectAll => {
            return None;
        }
    })
}

fn has_chord(chords: &[Keystroke], chord: &Keystroke) -> bool {
    chords.iter().any(|other| same_chord(other, chord))
}

/// Bind every shortcut in a group in one batch at startup.
pub(crate) fn bind_group(cx: &mut App, group: ShortcutGroup) {
    let keymap = Keymap::global(cx);
    let bindings: Vec<_> = Shortcut::ALL
        .into_iter()
        .filter(|s| s.group() == group)
        .flat_map(|s| {
            keymap
                .bindings(s)
                .iter()
                .filter_map(move |ks| binding(s, &ks.unparse()))
        })
        .collect();
    cx.bind_keys(bindings);
}

/// Scoped `NoAction` on plain Tab / Shift+Tab inside terminals so GPUI Component
/// does not steal tab or back-tab input from shells while reverse-Tab navigation
/// keeps working across dialogs, sidebars, and toolbars. Call after library bindings.
pub(crate) fn disable_terminal_tab_navigation(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, Some("TerminalSession")),
        KeyBinding::new("shift-tab", NoAction, Some("TerminalSession")),
    ]);
}

pub(crate) fn rebind(cx: &mut App, previous: &Keymap, current: &Keymap) {
    let mut vacated = Vec::new();
    let mut added = Vec::new();
    for s in Shortcut::ALL {
        let Some(ctx) = context(s) else { continue };
        let (before, after) = (previous.bindings(s), current.bindings(s));
        vacated.extend(
            before
                .iter()
                .filter(|c| !has_chord(after, c))
                .map(|c| KeyBinding::new(&c.unparse(), NoAction, Some(ctx))),
        );
        added.extend(
            after
                .iter()
                .filter(|c| !has_chord(before, c))
                .filter_map(|c| binding(s, &c.unparse())),
        );
    }
    cx.bind_keys(vacated.into_iter().chain(added));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_chord_builds_a_binding_or_belongs_to_the_terminal() {
        for shortcut in Shortcut::ALL {
            for chord in shortcut.defaults() {
                assert_eq!(
                    binding(shortcut, chord).is_some(),
                    shortcut.group() != ShortcutGroup::Terminal,
                    "{shortcut:?} {chord}"
                );
            }
        }
    }
}
