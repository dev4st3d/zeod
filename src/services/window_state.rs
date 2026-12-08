//! Saved window geometry, multi-display visibility validation, and launch directory resolution.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_json, save_json};
use crate::theme::terminal_manager::TITLEBAR_HEIGHT;

pub(crate) const MIN_WINDOW_WIDTH: f32 = 800.0;
pub(crate) const MIN_WINDOW_HEIGHT: f32 = 540.0;
pub(crate) const DEFAULT_WINDOW_WIDTH: f32 = 1440.0;
pub(crate) const DEFAULT_WINDOW_HEIGHT: f32 = 900.0;

const MIN_VISIBLE_TITLEBAR_WIDTH: f32 = 120.0;
const MIN_VISIBLE_TITLEBAR_HEIGHT: f32 = 24.0;
const WINDOW_STATE_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl Rect {
    pub(crate) fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn overlap_area(self, other: Self) -> (f32, f32) {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.width).min(other.x + other.width);
        let y1 = (self.y + self.height).min(other.y + other.height);
        ((x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum WindowMode {
    #[default]
    Windowed,
    Maximized,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedWindow {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    #[serde(default)]
    pub(crate) mode: WindowMode,
}

impl SavedWindow {
    fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= MIN_WINDOW_WIDTH
            && self.height >= MIN_WINDOW_HEIGHT
    }

    fn rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

/// Compute the initial window geometry, falling back to centered defaults if no
/// saved state exists or if the saved titlebar would sit off every connected display.
pub(crate) fn resolve_window_bounds(
    saved: Option<SavedWindow>,
    displays: &[Rect],
    primary: Rect,
) -> (Rect, WindowMode) {
    if let Some(saved) = saved.filter(|saved| saved.is_valid()) {
        let titlebar = Rect::new(saved.x, saved.y, saved.width, TITLEBAR_HEIGHT);
        let visible = displays.iter().any(|display| {
            let (w, h) = titlebar.overlap_area(*display);
            w >= MIN_VISIBLE_TITLEBAR_WIDTH && h >= MIN_VISIBLE_TITLEBAR_HEIGHT
        });
        if visible {
            return (saved.rect(), saved.mode);
        }
    }
    let width = DEFAULT_WINDOW_WIDTH.min((primary.width - 48.0).max(640.0));
    let height = DEFAULT_WINDOW_HEIGHT.min((primary.height - 80.0).max(480.0));
    let x = primary.x + ((primary.width - width) / 2.0).max(0.0);
    let y = primary.y + ((primary.height - height) / 2.0).max(0.0);
    (Rect::new(x, y, width, height), WindowMode::Windowed)
}

/// Resolve an optional folder argument passed on the command line (e.g. `zeod .`).
/// Returns `(fallback_or_requested_dir, explicit_project_to_activate)`.
pub(crate) fn resolve_launch_directory<I>(args: I, cwd: &Path) -> (PathBuf, Option<PathBuf>)
where
    I: IntoIterator<Item = OsString>,
{
    for arg in args {
        let text = arg.to_string_lossy();
        if text.is_empty() || text.starts_with('-') {
            continue;
        }
        let path = PathBuf::from(&arg);
        let resolved = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        if let Ok(canonical) = fs::canonicalize(&resolved)
            && canonical.is_dir()
        {
            let clean = super::paths::without_windows_verbatim_prefix(&canonical);
            return (clean.clone(), Some(clean));
        }
        break;
    }
    (cwd.to_path_buf(), None)
}

#[derive(Deserialize, Serialize)]
struct StoredWindowState {
    version: u32,
    #[serde(flatten)]
    window: SavedWindow,
}

pub(crate) fn load(path: &Path) -> io::Result<Option<SavedWindow>> {
    let Some(stored) = load_json::<StoredWindowState>(path)? else {
        return Ok(None);
    };
    if stored.version != WINDOW_STATE_VERSION {
        return Err(invalid_data("Unsupported window state version"));
    }
    if !stored.window.is_valid() {
        return Err(invalid_data("Window bounds are out of range"));
    }
    Ok(Some(stored.window))
}

pub(crate) fn save(path: &Path, window: SavedWindow) -> io::Result<()> {
    if !window.is_valid() {
        return Err(invalid_data("Window bounds are out of range"));
    }
    save_json(
        path,
        &StoredWindowState {
            version: WINDOW_STATE_VERSION,
            window,
        },
    )
}
