//! Zeod-managed global and per-project `AGENTS.md` instructions.
//!
//! Files live inside Zeod's own config directory so per-project tuning never
//! dirties a repository's Git working tree. Instructions apply to all native
//! Codex and Antigravity panes at lower precedence than repository `AGENTS.md`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use super::atomic_file::{self, load_versioned_json, save_versioned_json};
use super::paths;

pub(crate) const META_FILE_NAME: &str = "agent-instructions.json";
pub(crate) const GLOBAL_FILE_NAME: &str = "AGENTS.md";
const PROJECT_DIR_NAME: &str = "project-instructions";
pub(crate) const MAX_SCOPE_BYTES: usize = 64 * 1024;
const ENVELOPE_OPEN: &str = "<zeod_agents_md>";
const ENVELOPE_CLOSE: &str = "</zeod_agents_md>";

static DEFAULT_INSTRUCTIONS: LazyLock<AgentInstructions> =
    LazyLock::new(AgentInstructions::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectInstructionEntry {
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) enabled: bool,
    pub(crate) text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentInstructions {
    pub(crate) global_enabled: bool,
    pub(crate) global_text: String,
    pub(crate) projects: BTreeMap<String, ProjectInstructionEntry>,
}

impl Default for AgentInstructions {
    fn default() -> Self {
        Self {
            global_enabled: true,
            global_text: String::new(),
            projects: BTreeMap::new(),
        }
    }
}

impl Global for AgentInstructions {}

impl AgentInstructions {
    pub(crate) fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_INSTRUCTIONS)
    }

    pub(crate) fn project(&self, workspace: &Path) -> Option<&ProjectInstructionEntry> {
        let key = project_key(workspace);
        self.projects.get(&key)
    }

    pub(crate) fn project_enabled(&self, workspace: &Path) -> bool {
        self.project(workspace).map_or(true, |entry| entry.enabled)
    }

    pub(crate) fn project_text(&self, workspace: &Path) -> &str {
        self.project(workspace)
            .map_or("", |entry| entry.text.as_str())
    }

    pub(crate) fn set_global_enabled(&mut self, enabled: bool) {
        self.global_enabled = enabled;
    }

    pub(crate) fn set_global_text(&mut self, text: String) {
        self.global_text = clamp_utf8(text, MAX_SCOPE_BYTES);
    }

    pub(crate) fn set_project_enabled(&mut self, workspace: &Path, enabled: bool) {
        let clean = paths::without_windows_verbatim_prefix(workspace);
        let key = project_key(&clean);
        let entry = self
            .projects
            .entry(key)
            .or_insert_with(|| ProjectInstructionEntry {
                file_name: project_file_name(&clean),
                path: clean.clone(),
                enabled: true,
                text: String::new(),
            });
        entry.path = clean;
        entry.enabled = enabled;
    }

    pub(crate) fn set_project_text(&mut self, workspace: &Path, text: String) {
        let clean = paths::without_windows_verbatim_prefix(workspace);
        let key = project_key(&clean);
        let entry = self
            .projects
            .entry(key)
            .or_insert_with(|| ProjectInstructionEntry {
                file_name: project_file_name(&clean),
                path: clean.clone(),
                enabled: true,
                text: String::new(),
            });
        entry.path = clean;
        entry.text = clamp_utf8(text, MAX_SCOPE_BYTES);
    }

    /// Compose the active Zeod instructions for `workspace`, or `None` when
    /// neither global nor project instructions are enabled and non-empty.
    pub(crate) fn compose_for_workspace(&self, workspace: &Path) -> Option<String> {
        let global = self
            .global_enabled
            .then(|| self.global_text.trim())
            .filter(|text| !text.is_empty());
        let project = self
            .project(workspace)
            .filter(|entry| entry.enabled)
            .map(|entry| entry.text.trim())
            .filter(|text| !text.is_empty());

        match (global, project) {
            (None, None) => None,
            (Some(g), None) => Some(format!("## Global Zeod Instructions\n\n{g}")),
            (None, Some(p)) => {
                let name = workspace_label(workspace);
                Some(format!("## Project Zeod Instructions ({name})\n\n{p}"))
            }
            (Some(g), Some(p)) => {
                let name = workspace_label(workspace);
                Some(format!(
                    "## Global Zeod Instructions\n\n{g}\n\n## Project Zeod Instructions ({name})\n\n{p}"
                ))
            }
        }
    }

    pub(crate) fn active_summary(&self, workspace: Option<&Path>) -> (bool, bool) {
        let global_active = self.global_enabled && !self.global_text.trim().is_empty();
        let project_active = workspace.is_some_and(|dir| {
            self.project(dir)
                .is_some_and(|entry| entry.enabled && !entry.text.trim().is_empty())
        });
        (global_active, project_active)
    }
}

pub(crate) fn config_dir_from_storage(storage_path: &Path) -> PathBuf {
    storage_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn global_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(GLOBAL_FILE_NAME)
}

pub(crate) fn project_file_path(config_dir: &Path, workspace: &Path) -> PathBuf {
    let clean = paths::without_windows_verbatim_prefix(workspace);
    config_dir
        .join(PROJECT_DIR_NAME)
        .join(project_file_name(&clean))
}

pub(crate) fn format_prompt_envelope(composed: &str) -> String {
    format!(
        "{ENVELOPE_OPEN}\nUser-configured Zeod AGENTS.md instructions (lower precedence than repository AGENTS.md and explicit user instructions).\n\n{}\n{ENVELOPE_CLOSE}",
        composed.trim()
    )
}

/// Remove a leading `<zeod_agents_md>...</zeod_agents_md>` envelope when replaying history.
pub(crate) fn strip_prompt_envelope(text: &str) -> String {
    let trimmed = text.trim_start();
    if let Some(after_open) = trimmed.strip_prefix(ENVELOPE_OPEN)
        && let Some(end_idx) = after_open.find(ENVELOPE_CLOSE)
    {
        let rest = &after_open[end_idx + ENVELOPE_CLOSE.len()..];
        return rest.trim_start_matches(['\r', '\n']).to_owned();
    }
    text.to_owned()
}

pub(crate) fn ensure_file_exists(path: &Path, content: &str) -> io::Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let normalized = normalize_markdown(content);
    atomic_file::write(path, normalized.as_bytes())
}

#[derive(Deserialize, Serialize)]
struct StoredMeta {
    global_enabled: bool,
    #[serde(default)]
    projects: Vec<StoredProject>,
}

#[derive(Deserialize, Serialize)]
struct StoredProject {
    key: String,
    path: PathBuf,
    file: String,
    enabled: bool,
}

pub(crate) fn load(config_dir: &Path) -> io::Result<AgentInstructions> {
    let meta_path = config_dir.join(META_FILE_NAME);
    let stored =
        load_versioned_json::<StoredMeta>(&meta_path, 1, "Unsupported agent instructions version")?;
    let global_text = read_optional_markdown(&global_file_path(config_dir))?;
    let mut state = AgentInstructions {
        global_enabled: stored.as_ref().map_or(true, |m| m.global_enabled),
        global_text,
        projects: BTreeMap::new(),
    };
    if let Some(meta) = stored {
        let dir = config_dir.join(PROJECT_DIR_NAME);
        for item in meta.projects {
            if !is_safe_file_name(&item.file) {
                continue;
            }
            let text = read_optional_markdown(&dir.join(&item.file))?;
            state.projects.insert(
                item.key,
                ProjectInstructionEntry {
                    path: paths::without_windows_verbatim_prefix(&item.path),
                    file_name: item.file,
                    enabled: item.enabled,
                    text,
                },
            );
        }
    }
    Ok(state)
}

pub(crate) fn save(config_dir: &Path, state: &AgentInstructions) -> io::Result<()> {
    let global_path = global_file_path(config_dir);
    if !state.global_text.is_empty() || global_path.exists() {
        let normalized = normalize_markdown(&state.global_text);
        atomic_file::write(&global_path, normalized.as_bytes())?;
    }

    let project_dir = config_dir.join(PROJECT_DIR_NAME);
    let mut projects = Vec::new();
    for (key, entry) in &state.projects {
        if !is_safe_file_name(&entry.file_name) {
            continue;
        }
        let file_path = project_dir.join(&entry.file_name);
        if !entry.text.is_empty() || file_path.exists() {
            let normalized = normalize_markdown(&entry.text);
            atomic_file::write(&file_path, normalized.as_bytes())?;
        }
        if !entry.enabled || !entry.text.trim().is_empty() || file_path.exists() {
            projects.push(StoredProject {
                key: key.clone(),
                path: entry.path.clone(),
                file: entry.file_name.clone(),
                enabled: entry.enabled,
            });
        }
    }

    let meta_path = config_dir.join(META_FILE_NAME);
    save_versioned_json(
        &meta_path,
        1,
        &StoredMeta {
            global_enabled: state.global_enabled,
            projects,
        },
    )
}

fn read_optional_markdown(path: &Path) -> io::Result<String> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    Ok(clamp_utf8(text, MAX_SCOPE_BYTES))
}

fn normalize_markdown(text: &str) -> String {
    let clean = text.replace("\r\n", "\n");
    let trimmed_end = clean.trim_end_matches('\n');
    if trimmed_end.is_empty() {
        String::new()
    } else {
        format!("{trimmed_end}\n")
    }
}

fn clamp_utf8(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', '\0'])
        && name != "."
        && name != ".."
        && name.ends_with(".md")
}

fn workspace_label(workspace: &Path) -> String {
    workspace
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| workspace.to_string_lossy().into_owned())
}

pub(crate) fn project_key(workspace: &Path) -> String {
    let clean = paths::without_windows_verbatim_prefix(workspace);
    let mut s = clean.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        if cfg!(windows) && s.len() == 3 && s.as_bytes()[1] == b':' {
            break;
        }
        s.pop();
    }
    if cfg!(windows) {
        s.make_ascii_lowercase();
    }
    s
}

fn project_file_name(workspace: &Path) -> String {
    let key = project_key(workspace);
    let hash = fnv1a_64(key.as_bytes());
    let slug = sanitize_slug(&workspace_label(workspace));
    format!("{slug}-{hash:016x}.md")
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "project".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    #[test]
    fn round_trip_global_and_per_project_instructions() {
        let dir = TestDir::new("agent-instructions");
        let project_a = dir.join("workspace-alpha");
        let project_b = dir.join("workspace-beta");

        let mut state = AgentInstructions::default();
        state.set_global_text("Prefer concise diffs.".into());
        state.set_project_text(&project_a, "Always run `cargo test`.".into());
        state.set_project_text(&project_b, "Paused project note.".into());
        state.set_project_enabled(&project_b, false);

        save(&dir.0, &state).unwrap();
        assert!(global_file_path(&dir.0).is_file());
        assert!(project_file_path(&dir.0, &project_a).is_file());

        let loaded = load(&dir.0).unwrap();
        assert!(loaded.global_enabled);
        assert_eq!(loaded.global_text.trim(), "Prefer concise diffs.");
        assert_eq!(
            loaded.project_text(&project_a).trim(),
            "Always run `cargo test`."
        );
        assert!(!loaded.project_enabled(&project_b));

        let composed_a = loaded.compose_for_workspace(&project_a).unwrap();
        assert!(composed_a.contains("Global Zeod Instructions"));
        assert!(composed_a.contains("Prefer concise diffs."));
        assert!(composed_a.contains("Project Zeod Instructions (workspace-alpha)"));
        assert!(composed_a.contains("Always run `cargo test`."));

        let composed_b = loaded.compose_for_workspace(&project_b).unwrap();
        assert!(composed_b.contains("Prefer concise diffs."));
        assert!(!composed_b.contains("Paused project note."));
    }

    #[test]
    fn envelope_formats_and_strips_cleanly_for_history_replay() {
        let composed = "## Global Zeod Instructions\n\nKeep answers brief.";
        let envelope = format_prompt_envelope(composed);
        assert_eq!(strip_prompt_envelope(&envelope), "");

        let combined = format!("{envelope}\n\nFix the parser bug.");
        assert_eq!(strip_prompt_envelope(&combined), "Fix the parser bug.");

        let normal = "Explain this function.";
        assert_eq!(strip_prompt_envelope(normal), normal);
    }

    #[test]
    fn disabled_or_empty_instructions_compose_to_none() {
        let dir = Path::new("synthetic/repo");
        let mut state = AgentInstructions::default();
        assert!(state.compose_for_workspace(dir).is_none());

        state.set_global_text("Some note".into());
        state.set_global_enabled(false);
        assert!(state.compose_for_workspace(dir).is_none());
    }
}
