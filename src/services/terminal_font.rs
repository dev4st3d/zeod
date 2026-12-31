//! Independent terminal and agent font preferences with shared sizing and storage.

use std::io;
use std::path::Path;
use std::sync::LazyLock;

use gpui::{App, Global, SharedString};
use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};

pub(crate) const DEFAULT_FAMILY: &str = "IBM Plex Mono";
pub(crate) const DEFAULT_SIZE: f32 = crate::theme::T_MONO;
pub(crate) const MIN_SIZE: f32 = 9.0;
pub(crate) const MAX_SIZE: f32 = 24.0;
/// Multiple of the font size; 13 px at 1.4 gives the original 18 px rows.
pub(crate) const DEFAULT_LINE_HEIGHT: f32 = 1.4;
pub(crate) const MIN_LINE_HEIGHT: f32 = 1.0;
pub(crate) const MAX_LINE_HEIGHT: f32 = 1.8;
const LINE_HEIGHT_STEP: f32 = 0.1;
const MAX_FAMILY_LEN: usize = 128;

static DEFAULT_FONT: LazyLock<TerminalFont> = LazyLock::new(TerminalFont::default);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TerminalFont {
    pub(crate) family: SharedString,
    pub(crate) size: f32,
    pub(crate) line_height: f32,
}

impl Default for TerminalFont {
    fn default() -> Self {
        Self {
            family: DEFAULT_FAMILY.into(),
            size: DEFAULT_SIZE,
            line_height: DEFAULT_LINE_HEIGHT,
        }
    }
}

impl Global for TerminalFont {}

pub(crate) const AGENT_FAMILY: &str = crate::theme::terminal_manager::CHROME_FONT;
static DEFAULT_AGENT: LazyLock<TerminalFont> = LazyLock::new(|| TerminalFont {
    family: AGENT_FAMILY.into(),
    size: 14.0,
    line_height: 1.6,
});

#[derive(Clone, Debug)]
pub(crate) struct AgentFont(pub(crate) TerminalFont);

impl Global for AgentFont {}

impl AgentFont {
    pub(crate) fn global(cx: &App) -> &TerminalFont {
        cx.try_global::<Self>()
            .map_or(&DEFAULT_AGENT, |font| &font.0)
    }

    pub(crate) fn defaults() -> &'static TerminalFont {
        &DEFAULT_AGENT
    }

    pub(crate) fn load(path: &Path) -> io::Result<Self> {
        load_or_default(path, &DEFAULT_AGENT).map(Self)
    }
}

impl TerminalFont {
    pub(crate) fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_FONT)
    }

    /// Whole-pixel row height so cell rows stay aligned at every size.
    pub(crate) fn line_height_px(&self) -> f32 {
        (self.size * self.line_height).round().max(1.0)
    }

    pub(crate) fn with_family(&self, family: SharedString) -> Self {
        Self {
            family,
            ..self.clone()
        }
    }

    /// One step larger (`1`) or smaller (`-1`); `None` at the limit.
    pub(crate) fn stepped_size(&self, direction: i8) -> Option<Self> {
        let size = (self.size + f32::from(direction)).clamp(MIN_SIZE, MAX_SIZE);
        (size != self.size).then(|| Self {
            size,
            ..self.clone()
        })
    }

    pub(crate) fn stepped_line_height(&self, direction: i8) -> Option<Self> {
        let next = self.line_height + f32::from(direction) * LINE_HEIGHT_STEP;
        // Round to tenths so repeated steps do not accumulate float error.
        let line_height = ((next * 10.0).round() / 10.0).clamp(MIN_LINE_HEIGHT, MAX_LINE_HEIGHT);
        (line_height != self.line_height).then(|| Self {
            line_height,
            ..self.clone()
        })
    }

    pub(crate) fn is_default(&self) -> bool {
        *self == *DEFAULT_FONT
    }
}

#[derive(Deserialize, Serialize)]
struct StoredFont {
    family: String,
    size: f32,
    line_height: f32,
}

pub(crate) fn load(path: &Path) -> io::Result<TerminalFont> {
    load_or_default(path, &DEFAULT_FONT)
}

fn load_or_default(path: &Path, default: &TerminalFont) -> io::Result<TerminalFont> {
    let Some(stored) = load_versioned_json::<StoredFont>(path, 1, "Unsupported font version")?
    else {
        return Ok(default.clone());
    };
    let family = stored.family.trim();
    if family.is_empty()
        || family.chars().count() > MAX_FAMILY_LEN
        || family.chars().any(char::is_control)
    {
        return Err(invalid_data("Invalid font family"));
    }
    if !(MIN_SIZE..=MAX_SIZE).contains(&stored.size)
        || !(MIN_LINE_HEIGHT..=MAX_LINE_HEIGHT).contains(&stored.line_height)
    {
        return Err(invalid_data("Font size is out of range"));
    }
    Ok(TerminalFont {
        family: family.to_owned().into(),
        size: stored.size,
        line_height: stored.line_height,
    })
}

pub(crate) fn save(path: &Path, font: &TerminalFont) -> io::Result<()> {
    save_versioned_json(
        path,
        1,
        &StoredFont {
            family: font.family.to_string(),
            size: font.size,
            line_height: font.line_height,
        },
    )
}
