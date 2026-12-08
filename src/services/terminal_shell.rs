//! Default terminal shell preference and local shell discovery.
//!
//! Discovery reads only local executable paths without spawning subprocesses,
//! so opening Settings stays fast and deterministic.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_json, save_json};
use super::paths::{same_path, without_windows_verbatim_prefix};

const MAX_PROGRAM_LEN: usize = 512;

static DEFAULT_SHELL: LazyLock<TerminalShell> = LazyLock::new(TerminalShell::default);

/// Chosen shell executable for newly created terminals.
/// `None` uses the operating system default (`ComSpec` on Windows, `SHELL` elsewhere).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalShell {
    pub(crate) program: Option<PathBuf>,
}

impl Global for TerminalShell {}

impl TerminalShell {
    /// The active preference, or the system default before preferences have loaded.
    pub(crate) fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_SHELL)
    }

    pub(crate) fn is_default(&self) -> bool {
        self.program.is_none()
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (&self.program, &other.program) {
            (None, None) => true,
            (Some(left), Some(right)) => same_path(left, right),
            _ => false,
        }
    }

    pub(crate) fn label(&self) -> String {
        match &self.program {
            None => "System default".to_owned(),
            Some(path) => shell_label(path),
        }
    }

    pub(crate) fn prompt_preview(&self) -> &'static str {
        let name = self
            .program
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(str::to_ascii_lowercase);
        match name.as_deref() {
            Some("pwsh" | "pwsh.exe" | "powershell" | "powershell.exe") => "PS C:\\project> ",
            Some("bash" | "bash.exe" | "zsh" | "fish" | "sh") => "~/project $ ",
            Some("cmd" | "cmd.exe") => "C:\\project> ",
            _ => {
                #[cfg(windows)]
                {
                    "C:\\project> "
                }
                #[cfg(not(windows))]
                {
                    "~/project $ "
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShellChoice {
    pub(crate) shell: TerminalShell,
    pub(crate) label: String,
    pub(crate) detail: String,
}

impl ShellChoice {
    pub(crate) fn system_default() -> Self {
        Self {
            shell: TerminalShell::default(),
            label: "System default".to_owned(),
            detail: system_default_detail(),
        }
    }

    pub(crate) fn from_path(program: &Path) -> Self {
        let clean = without_windows_verbatim_prefix(program);
        let label = shell_label(&clean);
        let detail = clean
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_owned();
        Self {
            shell: TerminalShell {
                program: Some(clean),
            },
            label,
            detail,
        }
    }
}

pub(crate) fn shell_args(program: &Path) -> &'static [&'static str] {
    let name = program
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase);
    match name.as_deref() {
        Some("pwsh" | "pwsh.exe" | "powershell" | "powershell.exe") => &["-NoLogo"],
        Some("bash" | "bash.exe") => &["--login", "-i"],
        _ => &[],
    }
}

pub(crate) fn shell_label(program: &Path) -> String {
    let name = program
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Shell");
    match name.to_ascii_lowercase().as_str() {
        "pwsh" | "pwsh.exe" => "PowerShell 7".to_owned(),
        "powershell" | "powershell.exe" => "Windows PowerShell".to_owned(),
        "cmd" | "cmd.exe" => "Command Prompt".to_owned(),
        "bash" | "bash.exe" => {
            if is_git_bash(program) {
                "Git Bash".to_owned()
            } else {
                "Bash".to_owned()
            }
        }
        "zsh" => "Zsh".to_owned(),
        "fish" => "Fish".to_owned(),
        "sh" => "sh".to_owned(),
        _ => name.to_owned(),
    }
}

pub(crate) fn is_available(shell: &TerminalShell) -> bool {
    match &shell.program {
        None => true,
        Some(path) => path.is_file(),
    }
}

/// Discover installed local shells without running any external processes.
pub(crate) fn discover_shells() -> Vec<ShellChoice> {
    let mut choices = vec![ShellChoice::system_default()];
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut has_git_bash = false;
    let mut push_path = |path: PathBuf| {
        if !path.is_file() {
            return;
        }
        let clean = without_windows_verbatim_prefix(&path);
        if seen.iter().any(|existing| same_path(existing, &clean)) {
            return;
        }
        let choice = ShellChoice::from_path(&clean);
        // Git for Windows ships both `Git\bin\bash.exe` and `Git\usr\bin\bash.exe`; keep the first.
        if choice.label == "Git Bash" {
            if has_git_bash {
                return;
            }
            has_git_bash = true;
        }
        seen.push(clean);
        choices.push(choice);
    };

    #[cfg(windows)]
    {
        for path in windows_shell_candidates() {
            push_path(path);
        }
    }

    #[cfg(not(windows))]
    {
        for path in unix_shell_candidates() {
            push_path(path);
        }
    }

    choices
}

#[cfg(windows)]
fn windows_shell_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();

    // PowerShell 7 (`pwsh.exe`)
    for dir in &path_dirs {
        candidates.push(dir.join("pwsh.exe"));
    }
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(env_key) {
            candidates.push(PathBuf::from(base).join(r"PowerShell\7\pwsh.exe"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join(r"Microsoft\WindowsApps\pwsh.exe"));
    }

    // Windows PowerShell (`powershell.exe`)
    if let Some(root) = std::env::var_os("SystemRoot") {
        candidates
            .push(PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    }
    for dir in &path_dirs {
        candidates.push(dir.join("powershell.exe"));
    }

    // Git Bash (`bash.exe` under a Git installation)
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(env_key) {
            candidates.push(PathBuf::from(&base).join(r"Git\bin\bash.exe"));
            candidates.push(PathBuf::from(base).join(r"Git\usr\bin\bash.exe"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&local).join(r"Programs\Git\bin\bash.exe"));
        candidates.push(PathBuf::from(local).join(r"Programs\Git\usr\bin\bash.exe"));
    }
    for dir in &path_dirs {
        if dir.join("git.exe").is_file()
            && let Some(parent) = dir.parent()
        {
            candidates.push(parent.join(r"bin\bash.exe"));
            candidates.push(parent.join(r"usr\bin\bash.exe"));
        }
    }

    // Command Prompt (`cmd.exe`)
    if let Some(comspec) = std::env::var_os("ComSpec") {
        candidates.push(PathBuf::from(comspec));
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        candidates.push(PathBuf::from(root).join(r"System32\cmd.exe"));
    }

    candidates
}

#[cfg(not(windows))]
fn unix_shell_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(shell) = std::env::var_os("SHELL") {
        candidates.push(PathBuf::from(shell));
    }
    for path in [
        "/bin/zsh",
        "/usr/bin/zsh",
        "/bin/bash",
        "/usr/bin/bash",
        "/usr/bin/fish",
        "/usr/local/bin/fish",
        "/bin/sh",
    ] {
        candidates.push(PathBuf::from(path));
    }
    candidates
}

fn is_git_bash(program: &Path) -> bool {
    program.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| part.eq_ignore_ascii_case("git"))
    })
}

pub(crate) fn system_default_detail() -> String {
    #[cfg(windows)]
    let raw = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cmd.exe"));

    #[cfg(not(windows))]
    let raw = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));

    raw.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("shell")
        .to_owned()
}

#[derive(Deserialize, Serialize)]
struct StoredShell {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<String>,
}

pub(crate) fn load(path: &Path) -> io::Result<TerminalShell> {
    let Some(stored) = load_json::<StoredShell>(path)? else {
        return Ok(TerminalShell::default());
    };
    if stored.version != 1 {
        return Err(invalid_data("Unsupported terminal shell version"));
    }
    let program = match stored.program {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_PROGRAM_LEN
                || trimmed.chars().any(char::is_control)
            {
                return Err(invalid_data("Invalid terminal shell path"));
            }
            Some(without_windows_verbatim_prefix(Path::new(trimmed)))
        }
    };
    Ok(TerminalShell { program })
}

pub(crate) fn save(path: &Path, shell: &TerminalShell) -> io::Result<()> {
    save_json(
        path,
        &StoredShell {
            version: 1,
            program: shell
                .program
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        },
    )
}
