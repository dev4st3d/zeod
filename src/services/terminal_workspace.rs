//! Saved project folders and terminal layouts, independent of agent sessions.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::paths::{same_path, without_windows_verbatim_prefix};

pub(crate) const MAX_TERMINAL_TABS: usize = 8;
const WORKSPACE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TerminalProject {
    pub(crate) path: PathBuf,
    pub(crate) tab_count: usize,
    pub(crate) active_tab: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tab_titles: Vec<Option<String>>,
    #[serde(default)]
    pub(crate) checklist: super::checklist::Checklist,
    #[serde(default)]
    pub(crate) grid: super::terminal_grid::TerminalGrid,
}

impl TerminalProject {
    fn new(path: PathBuf) -> Self {
        Self {
            path: without_windows_verbatim_prefix(&path),
            tab_count: 1,
            active_tab: 0,
            tab_titles: Vec::new(),
            checklist: super::checklist::Checklist::default(),
            grid: super::terminal_grid::TerminalGrid::default(),
        }
    }

    pub(crate) fn update_layout(&mut self, count: usize, active: usize) {
        self.tab_count = count.clamp(1, MAX_TERMINAL_TABS);
        self.active_tab = active.min(self.tab_count - 1);
        self.normalize_tab_titles();
    }

    pub(crate) fn update_tab_titles(&mut self, titles: Vec<Option<String>>) {
        self.tab_titles = titles;
        self.normalize_tab_titles();
    }

    fn normalize_tab_titles(&mut self) {
        self.tab_titles.truncate(self.tab_count);
        for title in &mut self.tab_titles {
            *title = title.as_deref().and_then(sanitize_tab_title);
        }
        if self.tab_titles.iter().all(Option::is_none) {
            self.tab_titles.clear();
        }
    }
}

/// Trim a user-supplied tab title, rejecting empty strings or control characters.
pub(crate) fn sanitize_tab_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control))
        .then(|| trimmed.chars().take(64).collect())
}

/// New active index after removing `removed` from a list that now has `remaining` items.
pub(crate) fn selection_after_removal(active: usize, removed: usize, remaining: usize) -> usize {
    let last = remaining.saturating_sub(1);
    if active > removed {
        (active - 1).min(last)
    } else {
        active.min(last)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TerminalWorkspace {
    pub(crate) projects: Vec<TerminalProject>,
    pub(crate) active: usize,
    pub(crate) sidebar_visible: bool,
    #[serde(default)]
    pub(crate) inspector_visible: bool,
    #[serde(default)]
    pub(crate) sidebar_width: Option<u16>,
}

#[derive(Serialize, Deserialize)]
struct StoredWorkspace {
    version: u32,
    #[serde(flatten)]
    workspace: TerminalWorkspace,
}

impl TerminalWorkspace {
    pub(crate) fn new(initial_dir: PathBuf) -> Self {
        Self {
            projects: vec![TerminalProject::new(initial_dir)],
            active: 0,
            sidebar_visible: true,
            inspector_visible: false,
            sidebar_width: None,
        }
    }

    pub(crate) fn load(path: &Path, initial_dir: &Path) -> (Self, Option<String>) {
        let initial_dir =
            fs::canonicalize(initial_dir).unwrap_or_else(|_| initial_dir.to_path_buf());
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Self::new(initial_dir), None),
            Err(_) => return (
                Self::new(initial_dir),
                Some("Saved layout could not be read. It is preserved; reopen the app to retry, or choose Replace saved layout.".into()),
            ),
        };
        let mut workspace = match serde_json::from_slice::<StoredWorkspace>(&bytes) {
            Ok(stored) if stored.version == WORKSPACE_VERSION => stored.workspace,
            _ => return (
                Self::new(initial_dir),
                Some("Saved layout could not be restored. It is preserved; repair it and reopen the app, or choose Replace saved layout.".into()),
            ),
        };
        for project in &mut workspace.projects {
            if let Ok(path) = fs::canonicalize(&project.path) {
                project.path = path;
            }
        }
        workspace.normalize(&initial_dir);
        (workspace, None)
    }

    pub(crate) fn save_owned(mut self, path: &Path) -> io::Result<()> {
        self.normalize(Path::new("."));
        let bytes = serde_json::to_vec_pretty(&StoredWorkspace {
            version: WORKSPACE_VERSION,
            workspace: self,
        })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        super::atomic_file::write(path, &bytes)
    }

    pub(crate) fn insert_project(&mut self, path: PathBuf) -> usize {
        if let Some(i) = self.projects.iter().position(|p| same_path(&p.path, &path)) {
            self.active = i;
            return i;
        }
        self.projects.push(TerminalProject::new(path));
        self.active = self.projects.len() - 1;
        self.active
    }

    pub(crate) fn select_project(&mut self, index: usize) -> bool {
        if index >= self.projects.len() {
            return false;
        }
        self.active = index;
        true
    }

    pub(crate) fn remove_project(&mut self, index: usize) -> bool {
        if self.projects.len() <= 1 || index >= self.projects.len() {
            return false;
        }
        self.projects.remove(index);
        self.active = selection_after_removal(self.active, index, self.projects.len());
        true
    }

    fn normalize(&mut self, initial_dir: &Path) {
        self.sidebar_width = self.sidebar_width.map(|w| w.clamp(256, 420));
        let selected = self.projects.get(self.active).map(|p| p.path.clone());
        let mut unique = Vec::with_capacity(self.projects.len());
        for mut project in self.projects.drain(..) {
            project.path = without_windows_verbatim_prefix(&project.path);
            if project.path.as_os_str().is_empty()
                || unique
                    .iter()
                    .any(|e: &TerminalProject| same_path(&e.path, &project.path))
            {
                continue;
            }
            project.update_layout(project.tab_count, project.active_tab);
            project.grid.normalize();
            for s in &mut project.checklist.sections {
                s.normalize();
            }
            unique.push(project);
        }
        if unique.is_empty() {
            unique.push(TerminalProject::new(initial_dir.to_path_buf()));
        }
        self.active = selected
            .and_then(|path| unique.iter().position(|p| same_path(&p.path, &path)))
            .unwrap_or_else(|| self.active.min(unique.len() - 1));
        self.projects = unique;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::checklist;
    use crate::services::terminal_grid::{Axis, TerminalGrid};
    use crate::services::test_support::TestDir;

    #[test]
    fn workspace_roundtrips_and_preserves_corrupt_storage() {
        let root = TestDir::new("terminal-workspace");
        let path = root.join("layout.json");
        let mut ws = TerminalWorkspace::new(root.0.clone());
        ws.projects.push(TerminalProject {
            path: without_windows_verbatim_prefix(&root.0.join("temporarily-offline")),
            tab_count: 3,
            active_tab: 2,
            tab_titles: vec![Some("server".into()), None, Some("tests".into())],
            checklist: checklist::Checklist::default(),
            grid: TerminalGrid::new(2, 2),
        });
        assert!(ws.projects[1].grid.move_divider(Axis::Column, 0, 0.35, 0.1));
        (
            ws.active,
            ws.sidebar_visible,
            ws.sidebar_width,
            ws.inspector_visible,
        ) = (1, false, Some(376), true);
        ws.projects[0].checklist.sections[0].add("Task".into(), None);

        ws.clone().save_owned(&path).unwrap();
        assert_eq!(TerminalWorkspace::load(&path, &root.0), (ws, None));

        fs::write(&path, b"invalid json").unwrap();
        let (fallback, warning) = TerminalWorkspace::load(&path, &root.0);
        assert_eq!(fallback, TerminalWorkspace::new(root.0.clone()));
        assert!(warning.is_some() && fs::read(&path).unwrap() == b"invalid json");
    }

    #[test]
    fn normalization_deduplicates_bounds_and_handles_removal() {
        let mut ws = TerminalWorkspace::new("one".into());
        ws.projects[0].update_layout(90, 90);
        assert_eq!(
            (ws.projects[0].tab_count, ws.projects[0].active_tab),
            (MAX_TERMINAL_TABS, MAX_TERMINAL_TABS - 1)
        );
        assert_eq!(
            (
                ws.insert_project("two".into()),
                ws.insert_project("one".into())
            ),
            (1, 0)
        );
        assert!(ws.projects.len() == 2 && ws.remove_project(0) && !ws.remove_project(0));
        ws.sidebar_width = Some(900);
        ws.normalize(Path::new("fallback"));
        assert_eq!(ws.sidebar_width, Some(420));
    }
}
