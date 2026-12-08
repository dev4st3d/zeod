//! Saved project folders and terminal layouts, independent of agent sessions.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
            path: super::paths::without_windows_verbatim_prefix(&path),
            tab_count: 1,
            active_tab: 0,
            tab_titles: Vec::new(),
            checklist: super::checklist::Checklist::default(),
            grid: super::terminal_grid::TerminalGrid::default(),
        }
    }

    /// Mirror the live terminal view; that view owns tab creation and removal.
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
            *title = title
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                .map(|value| value.chars().take(64).collect());
        }
        if self.tab_titles.iter().all(Option::is_none) {
            self.tab_titles.clear();
        }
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

    /// Read on an I/O worker. Unavailable folders remain saved for later recovery.
    pub(crate) fn load(path: &Path, initial_dir: &Path) -> (Self, Option<String>) {
        let initial_dir =
            fs::canonicalize(initial_dir).unwrap_or_else(|_| initial_dir.to_path_buf());
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (Self::new(initial_dir), None);
            }
            Err(_) => {
                return (
                    Self::new(initial_dir),
                    Some("Saved layout could not be read. It is preserved; reopen the app to retry, or choose Replace saved layout.".into()),
                );
            }
        };
        let mut workspace = match serde_json::from_slice::<StoredWorkspace>(&bytes) {
            Ok(stored) if stored.version == WORKSPACE_VERSION => stored.workspace,
            _ => {
                return (
                    Self::new(initial_dir),
                    Some("Saved layout could not be restored. It is preserved; repair it and reopen the app, or choose Replace saved layout.".into()),
                );
            }
        };
        for project in &mut workspace.projects {
            if let Ok(path) = fs::canonicalize(&project.path) {
                project.path = path;
            }
        }
        workspace.normalize(&initial_dir);
        (workspace, None)
    }

    /// Persist layout and reminders; terminal processes and scrollback are not serialized.
    pub(crate) fn save_owned(mut self, path: &Path) -> io::Result<()> {
        self.normalize(Path::new("."));
        let stored = StoredWorkspace {
            version: WORKSPACE_VERSION,
            workspace: self,
        };
        let bytes = serde_json::to_vec_pretty(&stored)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        super::atomic_file::write(path, &bytes)
    }

    /// Insert a folder already validated and canonicalized by an I/O worker.
    pub(crate) fn insert_project(&mut self, path: PathBuf) -> usize {
        if let Some(index) = self
            .projects
            .iter()
            .position(|project| super::paths::same_path(&project.path, &path))
        {
            self.active = index;
            return index;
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
        self.sidebar_width = self.sidebar_width.map(|width| width.clamp(256, 420));
        let selected_path = self
            .projects
            .get(self.active)
            .map(|project| project.path.clone());
        let mut unique: Vec<TerminalProject> = Vec::with_capacity(self.projects.len());
        for mut project in self.projects.drain(..) {
            project.path = super::paths::without_windows_verbatim_prefix(&project.path);
            if project.path.as_os_str().is_empty()
                || unique
                    .iter()
                    .any(|existing| super::paths::same_path(&existing.path, &project.path))
            {
                continue;
            }
            project.update_layout(project.tab_count, project.active_tab);
            project.grid.normalize();
            for section in &mut project.checklist.sections {
                section.normalize();
            }
            unique.push(project);
        }
        if unique.is_empty() {
            unique.push(TerminalProject::new(initial_dir.to_path_buf()));
        }
        self.active = selected_path
            .and_then(|path| {
                unique
                    .iter()
                    .position(|project| super::paths::same_path(&project.path, &path))
            })
            .unwrap_or_else(|| self.active.min(unique.len() - 1));
        self.projects = unique;
    }
}

fn selection_after_removal(active: usize, removed: usize, remaining: usize) -> usize {
    if active > removed {
        (active - 1).min(remaining - 1)
    } else {
        active.min(remaining - 1)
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
        let mut workspace = TerminalWorkspace::new(root.0.clone());
        workspace.projects.push(TerminalProject {
            path: super::super::paths::without_windows_verbatim_prefix(
                &root.0.join("temporarily-offline"),
            ),
            tab_count: 3,
            active_tab: 2,
            tab_titles: vec![Some("server".into()), None, Some("tests".into())],
            checklist: checklist::Checklist::default(),
            grid: TerminalGrid::new(2, 2),
        });
        assert!(
            workspace.projects[1]
                .grid
                .move_divider(Axis::Column, 0, 0.35, 0.1)
        );
        workspace.active = 1;
        workspace.sidebar_visible = false;
        workspace.sidebar_width = Some(376);
        workspace.inspector_visible = true;
        workspace.projects[0].checklist.sections[0].add("Task".into(), None);

        workspace.clone().save_owned(&path).unwrap();
        let (loaded, warning) = TerminalWorkspace::load(&path, &root.0);
        assert_eq!(loaded, workspace);
        assert_eq!(warning, None);

        fs::write(&path, b"invalid json").unwrap();
        let (fallback, warning) = TerminalWorkspace::load(&path, &root.0);
        assert_eq!(fallback, TerminalWorkspace::new(root.0.clone()));
        assert!(warning.is_some());
        assert_eq!(fs::read(&path).unwrap(), b"invalid json");
    }

    #[test]
    fn normalization_deduplicates_bounds_and_handles_removal() {
        let mut workspace = TerminalWorkspace::new("one".into());
        workspace.projects[0].update_layout(90, 90);
        assert_eq!(
            (
                workspace.projects[0].tab_count,
                workspace.projects[0].active_tab
            ),
            (MAX_TERMINAL_TABS, MAX_TERMINAL_TABS - 1)
        );
        assert_eq!(workspace.insert_project("two".into()), 1);
        assert_eq!(workspace.insert_project("one".into()), 0);
        assert_eq!(workspace.projects.len(), 2);
        assert!(workspace.remove_project(0));
        assert!(!workspace.remove_project(0));

        workspace.sidebar_width = Some(900);
        workspace.normalize(Path::new("fallback"));
        assert_eq!(workspace.sidebar_width, Some(420));
    }
}
