//! Saved window geometry, multi-display visibility validation, and launch directory resolution.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};
use crate::theme::terminal_manager::TITLEBAR_HEIGHT;

pub(crate) const MIN_WINDOW_WIDTH: f32 = 800.0;
pub(crate) const MIN_WINDOW_HEIGHT: f32 = 540.0;
pub(crate) const DEFAULT_WINDOW_WIDTH: f32 = 1440.0;
pub(crate) const DEFAULT_WINDOW_HEIGHT: f32 = 900.0;

const MIN_VISIBLE_TITLEBAR_WIDTH: f32 = 120.0;
const MIN_VISIBLE_TITLEBAR_HEIGHT: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Rect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl Rect {
    pub(crate) const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn overlap_area(self, other: Self) -> (f32, f32) {
        let w = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let h = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        (w.max(0.0), h.max(0.0))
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
    #[serde(flatten)]
    pub(crate) rect: Rect,
    #[serde(default)]
    pub(crate) mode: WindowMode,
}

impl SavedWindow {
    pub(crate) const fn new(x: f32, y: f32, width: f32, height: f32, mode: WindowMode) -> Self {
        Self {
            rect: Rect::new(x, y, width, height),
            mode,
        }
    }

    fn is_valid(self) -> bool {
        let r = self.rect;
        r.x.is_finite()
            && r.y.is_finite()
            && r.width.is_finite()
            && r.height.is_finite()
            && r.width >= MIN_WINDOW_WIDTH
            && r.height >= MIN_WINDOW_HEIGHT
    }
}

/// Compute initial window geometry, falling back to centered defaults if saved
/// state is absent or its titlebar would sit off every connected display.
pub(crate) fn resolve_window_bounds(
    saved: Option<SavedWindow>,
    displays: &[Rect],
    primary: Rect,
) -> (Rect, WindowMode) {
    if let Some(saved) = saved.filter(|s| s.is_valid()) {
        let titlebar = Rect::new(
            saved.rect.x,
            saved.rect.y,
            saved.rect.width,
            TITLEBAR_HEIGHT,
        );
        if displays.iter().any(|d| {
            let (w, h) = titlebar.overlap_area(*d);
            w >= MIN_VISIBLE_TITLEBAR_WIDTH && h >= MIN_VISIBLE_TITLEBAR_HEIGHT
        }) {
            return (saved.rect, saved.mode);
        }
    }
    let width = DEFAULT_WINDOW_WIDTH.min((primary.width - 48.0).max(640.0));
    let height = DEFAULT_WINDOW_HEIGHT.min((primary.height - 80.0).max(480.0));
    let x = primary.x + ((primary.width - width) / 2.0).max(0.0);
    let y = primary.y + ((primary.height - height) / 2.0).max(0.0);
    (Rect::new(x, y, width, height), WindowMode::Windowed)
}

/// Resolve an optional folder argument passed on the command line (e.g. `zeod .`).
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

pub(crate) fn load(path: &Path) -> io::Result<Option<SavedWindow>> {
    let Some(window) =
        load_versioned_json::<SavedWindow>(path, 1, "Unsupported window state version")?
    else {
        return Ok(None);
    };
    if !window.is_valid() {
        return Err(invalid_data("Window bounds are out of range"));
    }
    Ok(Some(window))
}

pub(crate) fn save(path: &Path, window: SavedWindow) -> io::Result<()> {
    if !window.is_valid() {
        return Err(invalid_data("Window bounds are out of range"));
    }
    save_versioned_json(path, 1, &window)
}
