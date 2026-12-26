//! Default terminal shell preference and local shell discovery.
//!
//! Discovery reads only local executable paths without spawning subprocesses,
//! so opening Settings stays fast and deterministic.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};
use super::paths::{same_path, without_windows_verbatim_prefix};

const MAX_PROGRAM_LEN: usize = 512;

static DEFAULT_SHELL: LazyLock<TerminalShell> = LazyLock::new(TerminalShell::default);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Pwsh,
    PowerShell,
    Cmd,
    Bash,
    Zsh,
    Fish,
    Sh,
    Other,
}

impl ShellKind {
    fn detect(program: &Path) -> Self {
        let Some(name) = program.file_name().and_then(|n| n.to_str()) else {
            return Self::Other;
        };
        if name.eq_ignore_ascii_case("pwsh") || name.eq_ignore_ascii_case("pwsh.exe") {
            Self::Pwsh
        } else if name.eq_ignore_ascii_case("powershell")
            || name.eq_ignore_ascii_case("powershell.exe")
        {
            Self::PowerShell
        } else if name.eq_ignore_ascii_case("cmd") || name.eq_ignore_ascii_case("cmd.exe") {
            Self::Cmd
        } else if name.eq_ignore_ascii_case("bash") || name.eq_ignore_ascii_case("bash.exe") {
            Self::Bash
        } else if name.eq_ignore_ascii_case("zsh") {
            Self::Zsh
        } else if name.eq_ignore_ascii_case("fish") {
            Self::Fish
        } else if name.eq_ignore_ascii_case("sh") {
            Self::Sh
        } else {
            Self::Other
        }
    }
}

/// Chosen shell executable for newly created terminals.
/// `None` uses the operating system default (`ComSpec` on Windows, `SHELL` elsewhere).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TerminalShell {
    pub(crate) program: Option<PathBuf>,
}

impl Global for TerminalShell {}

impl TerminalShell {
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
        match self.program.as_deref().map(ShellKind::detect) {
            Some(ShellKind::Pwsh | ShellKind::PowerShell) => "PS C:\\project> ",
            Some(ShellKind::Bash | ShellKind::Zsh | ShellKind::Fish | ShellKind::Sh) => {
                "~/project $ "
            }
            Some(ShellKind::Cmd) => "C:\\project> ",
            _ => {
                if cfg!(windows) {
                    "C:\\project> "
                } else {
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
            .and_then(|n| n.to_str())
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
    match ShellKind::detect(program) {
        ShellKind::Pwsh | ShellKind::PowerShell => &["-NoLogo"],
        ShellKind::Bash => &["--login", "-i"],
        _ => &[],
    }
}

pub(crate) fn shell_label(program: &Path) -> String {
    match ShellKind::detect(program) {
        ShellKind::Pwsh => "PowerShell 7".to_owned(),
        ShellKind::PowerShell => "Windows PowerShell".to_owned(),
        ShellKind::Cmd => "Command Prompt".to_owned(),
        ShellKind::Bash => if is_git_bash(program) {
            "Git Bash"
        } else {
            "Bash"
        }
        .to_owned(),
        ShellKind::Zsh => "Zsh".to_owned(),
        ShellKind::Fish => "Fish".to_owned(),
        ShellKind::Sh => "sh".to_owned(),
        ShellKind::Other => program
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Shell")
            .to_owned(),
    }
}

/// Short tab title derived from a shell name or path.
pub(crate) fn tab_title(shell: &str) -> String {
    let trimmed = shell.trim();
    if trimmed.is_empty() {
        return "Terminal".to_owned();
    }
    match ShellKind::detect(Path::new(trimmed)) {
        ShellKind::Pwsh | ShellKind::PowerShell => "PowerShell".to_owned(),
        ShellKind::Cmd => "Command Prompt".to_owned(),
        ShellKind::Bash => "Bash".to_owned(),
        ShellKind::Zsh => "Zsh".to_owned(),
        ShellKind::Fish => "Fish".to_owned(),
        ShellKind::Sh => "Shell".to_owned(),
        ShellKind::Other => Path::new(trimmed)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed)
            .to_owned(),
    }
}

pub(crate) fn is_available(shell: &TerminalShell) -> bool {
    shell.program.as_deref().is_none_or(Path::is_file)
}

/// Discover installed local shells without running any external processes.
pub(crate) fn discover_shells() -> Vec<ShellChoice> {
    let mut choices = vec![ShellChoice::system_default()];
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut has_git_bash = false;
    for path in shell_candidates() {
        if !path.is_file() {
            continue;
        }
        let clean = without_windows_verbatim_prefix(&path);
        if seen.iter().any(|existing| same_path(existing, &clean)) {
            continue;
        }
        let choice = ShellChoice::from_path(&clean);
        // Git for Windows ships both `Git\bin\bash.exe` and `Git\usr\bin\bash.exe`; keep the first.
        if choice.label == "Git Bash" {
            if has_git_bash {
                continue;
            }
            has_git_bash = true;
        }
        seen.push(clean);
        choices.push(choice);
    }
    choices
}

#[cfg(windows)]
fn shell_candidates() -> Vec<PathBuf> {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let mut out = Vec::with_capacity(24);
    fn push_env(out: &mut Vec<PathBuf>, var: &str, subs: &[&str]) {
        if let Some(base) = std::env::var_os(var) {
            let base = PathBuf::from(base);
            for sub in subs {
                out.push(if sub.is_empty() {
                    base.clone()
                } else {
                    base.join(sub)
                });
            }
        }
    }
    out.extend(path_dirs.iter().map(|d| d.join("pwsh.exe")));
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        push_env(&mut out, var, &[r"PowerShell\7\pwsh.exe"]);
    }
    push_env(
        &mut out,
        "LOCALAPPDATA",
        &[r"Microsoft\WindowsApps\pwsh.exe"],
    );
    push_env(
        &mut out,
        "SystemRoot",
        &[r"System32\WindowsPowerShell\v1.0\powershell.exe"],
    );
    out.extend(path_dirs.iter().map(|d| d.join("powershell.exe")));
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        push_env(
            &mut out,
            var,
            &[r"Git\bin\bash.exe", r"Git\usr\bin\bash.exe"],
        );
    }
    push_env(
        &mut out,
        "LOCALAPPDATA",
        &[
            r"Programs\Git\bin\bash.exe",
            r"Programs\Git\usr\bin\bash.exe",
        ],
    );
    for dir in &path_dirs {
        if dir.join("git.exe").is_file()
            && let Some(parent) = dir.parent()
        {
            out.push(parent.join(r"bin\bash.exe"));
            out.push(parent.join(r"usr\bin\bash.exe"));
        }
    }
    push_env(&mut out, "ComSpec", &[""]);
    push_env(&mut out, "SystemRoot", &[r"System32\cmd.exe"]);
    out
}

#[cfg(not(windows))]
fn shell_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::env::var_os("SHELL")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    out.extend(
        [
            "/bin/zsh",
            "/usr/bin/zsh",
            "/bin/bash",
            "/usr/bin/bash",
            "/usr/bin/fish",
            "/usr/local/bin/fish",
            "/bin/sh",
        ]
        .into_iter()
        .map(PathBuf::from),
    );
    out
}

fn is_git_bash(program: &Path) -> bool {
    program.components().any(|c| {
        c.as_os_str()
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
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("shell")
        .to_owned()
}

#[derive(Deserialize, Serialize)]
struct StoredShell {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<String>,
}

pub(crate) fn load(path: &Path) -> io::Result<TerminalShell> {
    let Some(stored) =
        load_versioned_json::<StoredShell>(path, 1, "Unsupported terminal shell version")?
    else {
        return Ok(TerminalShell::default());
    };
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
    save_versioned_json(
        path,
        1,
        &StoredShell {
            program: shell
                .program
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        },
    )
}
