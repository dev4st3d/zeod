//! Neutral palettes, plus Stone and Flint as warmer darks.
//! Slate, Moss, Kiln, Iris, and Umber tint a near-black base and pair it with one muted accent.

use std::cell::Cell;
use std::sync::LazyLock;

use gpui::{Rems, Rgba, SharedString, rems, rgba};

pub(crate) mod syntax;
pub(crate) mod terminal_manager;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Appearance {
    Black,
    Light,
    Graphite,
    Charcoal,
    Flint,
    #[default]
    Stone,
    Slate,
    Moss,
    Kiln,
    Iris,
    Umber,
}

const APPEARANCE_META: [(&str, &str); 11] = [
    ("black", "Black"),
    ("light", "Light"),
    ("graphite", "Graphite"),
    ("charcoal", "Charcoal"),
    ("flint", "Flint"),
    ("stone", "Stone"),
    ("slate", "Slate"),
    ("moss", "Moss"),
    ("kiln", "Kiln"),
    ("iris", "Iris"),
    ("umber", "Umber"),
];

impl Appearance {
    pub(crate) const ALL: [Self; 11] = [
        Self::Black,
        Self::Light,
        Self::Graphite,
        Self::Charcoal,
        Self::Flint,
        Self::Stone,
        Self::Slate,
        Self::Moss,
        Self::Kiln,
        Self::Iris,
        Self::Umber,
    ];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    pub(crate) const fn id(self) -> &'static str {
        APPEARANCE_META[self.index()].0
    }

    pub(crate) const fn label(self) -> &'static str {
        APPEARANCE_META[self.index()].1
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "midnight" => Some(Self::Black),
            "paper" | "linen" => Some(Self::Light),
            "evergreen" | "dusk" => Some(Self::Graphite),
            "ember" => Some(Self::Charcoal),
            _ => Self::ALL.into_iter().find(|a| a.id() == id),
        }
    }

    pub(crate) const fn is_dark(self) -> bool {
        !matches!(self, Self::Light)
    }

    const fn raw(self) -> &'static RawPalette {
        &PALETTES[self.index()]
    }

    pub(crate) fn swatch(self) -> Rgba {
        RESOLVED[self.index()].canvas
    }

    pub(crate) fn swatch_accent(self) -> Rgba {
        RESOLVED[self.index()].focus
    }
}

thread_local! {
    // Rendering and theme changes stay on GPUI's UI thread.
    static APPEARANCE: Cell<Appearance> = const { Cell::new(Appearance::Stone) };
}

pub(crate) fn appearance() -> Appearance {
    APPEARANCE.get()
}

pub(crate) fn set_appearance(appearance: Appearance) {
    APPEARANCE.set(appearance);
}

struct RawPalette {
    canvas: u32,
    chrome: u32,
    success: u32,
    floor: u32,
    panel_hover: u32,
    edge: u32,
    bone: u32,
    ash: u32,
    focus: u32,
    accent_hover: u32,
    accent_pressed: u32,
    on_accent: u32,
    error: u32,
    error_wash: u32,
    selection: u32,
    modified: u32,
    diff_added: u32,
}

macro_rules! pal {
    (
        $canvas:expr, $chrome:expr, $success:expr, $floor:expr, $hover:expr, $edge:expr,
        $bone:expr, $ash:expr, $focus:expr, $ah:expr, $ap:expr, $oa:expr,
        $err:expr, $ew:expr, $sel:expr, $mod_:expr, $da:expr
    ) => {
        RawPalette {
            canvas: $canvas,
            chrome: $chrome,
            success: $success,
            floor: $floor,
            panel_hover: $hover,
            edge: $edge,
            bone: $bone,
            ash: $ash,
            focus: $focus,
            accent_hover: $ah,
            accent_pressed: $ap,
            on_accent: $oa,
            error: $err,
            error_wash: $ew,
            selection: $sel,
            modified: $mod_,
            diff_added: $da,
        }
    };
}

const PALETTES: [RawPalette; 11] = [
    // Black
    pal!(
        0x080808ff, 0x141414ff, 0x99bda3ff, 0x101010ff, 0x1d1d1dff, 0x303030ff, 0xeeeeeeff,
        0xabababff, 0xdededeff, 0xeeeeeeff, 0xbbbbbbff, 0x121212ff, 0xd4a0a0ff, 0x2b1e1eff,
        0x282828ff, 0xe0b07aff, 0x17251cff
    ),
    // Light
    pal!(
        0xfcfcfcff, 0xf7f7f7ff, 0x326047ff, 0xf3f3f3ff, 0xeaeaeaff, 0xd5d5d5ff, 0x242424ff,
        0x616161ff, 0x404040ff, 0x303030ff, 0x242424ff, 0xffffffff, 0x954545ff, 0xf6eaeaff,
        0xe4e4e4ff, 0x8a541cff, 0xe8f1eaff
    ),
    // Graphite
    pal!(
        0x171717ff, 0x232323ff, 0xa5bdaaff, 0x1e1e1eff, 0x2c2c2cff, 0x424242ff, 0xeaeaeaff,
        0xb3b3b3ff, 0xc9c9c9ff, 0xeeeeeeff, 0xbbbbbbff, 0x202020ff, 0xcfa2a2ff, 0x332626ff,
        0x383838ff, 0xe0b07aff, 0x223027ff
    ),
    // Charcoal
    pal!(
        0x262626ff, 0x313131ff, 0xacc8b3ff, 0x2c2c2cff, 0x3b3b3bff, 0x535353ff, 0xf2f2f2ff,
        0xbdbdbdff, 0xdadadaff, 0xeeeeeeff, 0xbbbbbbff, 0x282828ff, 0xd9b0b0ff, 0x453232ff,
        0x494949ff, 0xe8b888ff, 0x2a3c30ff
    ),
    // Flint
    pal!(
        0x161310ff, 0x211e1aff, 0xadc4aaff, 0x1c1916ff, 0x2a2622ff, 0x3e3934ff, 0xf4efe8ff,
        0xc8c1b8ff, 0xe2dbd2ff, 0xf4efe8ff, 0xb8b1a8ff, 0x100e0cff, 0xd4aea4ff, 0x2e2422ff,
        0x322e2aff, 0xe4be92ff, 0x1e2c20ff
    ),
    // Stone
    pal!(
        0x3a3632ff, 0x46413cff, 0xb3c9b0ff, 0x413c38ff, 0x4e4944ff, 0x655f59ff, 0xf4efe8ff,
        0xd0c9c0ff, 0xe6dfd6ff, 0xf4efe8ff, 0xc6bfb6ff, 0x2e2b28ff, 0xd9b3a8ff, 0x4a3c38ff,
        0x524c47ff, 0xe8c49aff, 0x3a4a3cff
    ),
    // Slate
    pal!(
        0x12151aff, 0x1c2027ff, 0xa3c9aeff, 0x171b21ff, 0x242931ff, 0x363d48ff, 0xe8ecf1ff,
        0xb4bcc8ff, 0x8fb4e0ff, 0xa7c5eaff, 0x7a9fccff, 0x0f1318ff, 0xe0a3a3ff, 0x2e1f22ff,
        0x2a3441ff, 0xe3bb8aff, 0x1a2a22ff
    ),
    // Moss
    pal!(
        0x121512ff, 0x1c201cff, 0xa8d0b4ff, 0x171b17ff, 0x242923ff, 0x373f36ff, 0xebefe6ff,
        0xb6c0b3ff, 0xa9c79aff, 0xbfd8b1ff, 0x93b384ff, 0x10140fff, 0xdcaaa0ff, 0x2f2220ff,
        0x2b3529ff, 0xe2bf8cff, 0x1d2c20ff
    ),
    // Kiln
    pal!(
        0x171412ff, 0x221e1bff, 0xafc6a6ff, 0x1d1917ff, 0x2b2622ff, 0x413a34ff, 0xf3ede6ff,
        0xc8bfb5ff, 0xdea283ff, 0xebb89cff, 0xc98c6dff, 0x16110eff, 0xe6a3a8ff, 0x30201fff,
        0x3a2c25ff, 0xe6c28aff, 0x1f2b1fff
    ),
    // Iris
    pal!(
        0x141319ff, 0x1e1d25ff, 0xa8cbb2ff, 0x19181fff, 0x26252eff, 0x3a3848ff, 0xeeecf4ff,
        0xbdb9ccff, 0xb3a6e6ff, 0xc7bdf0ff, 0x9d8fd4ff, 0x131119ff, 0xe0a6adff, 0x2f1f25ff,
        0x2f2c40ff, 0xe3bf8eff, 0x1b2a22ff
    ),
    // Umber
    pal!(
        0x0e0c0aff, 0x1a1612ff, 0xa7c5a1ff, 0x14110eff, 0x231e19ff, 0x363028ff, 0xf2ece2ff,
        0xc6bdb0ff, 0xd8b87eff, 0xe6ca96ff, 0xc2a268ff, 0x120f0aff, 0xe0a1a5ff, 0x2a1d1eff,
        0x2e271dff, 0xe5b07aff, 0x182519ff
    ),
];

const IGNORED_WEIGHT_DARK: f32 = 0.5;
const IGNORED_WEIGHT_LIGHT: f32 = 0.62;
const DIFF_EMPHASIS_WEIGHT: f32 = 0.2;

const GIT_DARK_ADDED: u32 = 0x7fd99bff;
const GIT_DARK_MODIFIED: u32 = 0xf2b35cff;
const GIT_LIGHT_ADDED: u32 = 0x17692fff;
const GIT_LIGHT_MODIFIED: u32 = 0x8a4d00ff;

fn blend(base: u32, tone: u32, weight: f32) -> u32 {
    let ch = |shift: u32| {
        let b = ((base >> shift) & 0xff) as f32;
        let t = ((tone >> shift) & 0xff) as f32;
        (b + (t - b) * weight).round() as u32
    };
    (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | 0xff
}

/// Pre-resolved `Rgba` tokens per appearance so every `theme::*()` call is a direct copy.
struct ResolvedPalette {
    canvas: Rgba,
    chrome: Rgba,
    success: Rgba,
    floor: Rgba,
    panel_lift: Rgba,
    panel_hover: Rgba,
    edge: Rgba,
    bone: Rgba,
    ash: Rgba,
    focus: Rgba,
    accent_hover: Rgba,
    accent_pressed: Rgba,
    on_accent: Rgba,
    error: Rgba,
    error_wash: Rgba,
    scrim: Rgba,
    selection: Rgba,
    modified: Rgba,
    git_added: Rgba,
    git_modified: Rgba,
    git_ignored: Rgba,
    diff_added: Rgba,
    diff_added_emphasis: Rgba,
    diff_removed_emphasis: Rgba,
}

static RESOLVED: LazyLock<[ResolvedPalette; 11]> = LazyLock::new(|| {
    Appearance::ALL.map(|a| {
        let p = a.raw();
        let dark = a.is_dark();
        let w = if dark {
            IGNORED_WEIGHT_DARK
        } else {
            IGNORED_WEIGHT_LIGHT
        };
        ResolvedPalette {
            canvas: rgba(p.canvas),
            chrome: rgba(p.chrome),
            success: rgba(p.success),
            floor: rgba(p.floor),
            panel_lift: rgba(if dark { p.chrome } else { 0xffffffff }),
            panel_hover: rgba(p.panel_hover),
            edge: rgba(p.edge),
            bone: rgba(p.bone),
            ash: rgba(p.ash),
            focus: rgba(p.focus),
            accent_hover: rgba(p.accent_hover),
            accent_pressed: rgba(p.accent_pressed),
            on_accent: rgba(p.on_accent),
            error: rgba(p.error),
            error_wash: rgba(p.error_wash),
            scrim: rgba(if dark { 0x000000b8 } else { 0x00000066 }),
            selection: rgba(p.selection),
            modified: rgba(p.modified),
            git_added: rgba(if dark {
                GIT_DARK_ADDED
            } else {
                GIT_LIGHT_ADDED
            }),
            git_modified: rgba(if dark {
                GIT_DARK_MODIFIED
            } else {
                GIT_LIGHT_MODIFIED
            }),
            git_ignored: rgba(blend(p.floor, p.bone, w)),
            diff_added: rgba(p.diff_added),
            diff_added_emphasis: rgba(blend(p.diff_added, p.success, DIFF_EMPHASIS_WEIGHT)),
            diff_removed_emphasis: rgba(blend(p.error_wash, p.error, DIFF_EMPHASIS_WEIGHT)),
        }
    })
});

#[inline]
fn resolved() -> &'static ResolvedPalette {
    &RESOLVED[appearance().index()]
}

pub(crate) fn mono() -> SharedString {
    crate::fonts::mono()
}

pub(crate) fn text_size(pixels: f32) -> Rems {
    rems(pixels / 16.0)
}

pub(crate) const T_MONO: f32 = 13.0;

#[inline]
pub(crate) fn tint(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}

macro_rules! color_getters {
    ($($name:ident => $field:ident),* $(,)?) => {
        $(#[inline] pub(crate) fn $name() -> Rgba { resolved().$field })*
    };
}

color_getters!(
    canvas => canvas,
    chrome => chrome,
    success => success,
    floor => floor,
    panel => floor,
    panel_lift => panel_lift,
    panel_hover => panel_hover,
    edge => edge,
    edge_hard => ash,
    edge_soft => edge,
    bone => bone,
    bone_dim => bone,
    ash => ash,
    smoke => ash,
    focus => focus,
    accent_hover => accent_hover,
    accent_pressed => accent_pressed,
    error => error,
    error_wash => error_wash,
    scrim => scrim,
    selection => selection,
    on_accent => on_accent,
    working => ash,
    modified => modified,
    git_added => git_added,
    git_modified => git_modified,
    git_ignored => git_ignored,
    diff_added => diff_added,
    diff_removed => error_wash,
    diff_empty => chrome,
    diff_added_emphasis => diff_added_emphasis,
    diff_removed_emphasis => diff_removed_emphasis,
);

const ANSI_LIGHT: [u32; 16] = [
    0x242424ff, 0x9e3238ff, 0x2f6843ff, 0x765b00ff, 0x315ea3ff, 0x854080ff, 0x226d70ff, 0x616161ff,
    0x616161ff, 0xb13c40ff, 0x316c45ff, 0x7d6000ff, 0x395f9bff, 0x90518aff, 0x267076ff, 0x494949ff,
];

const ANSI_DARK: [u32; 16] = [
    0xaaaaaaff, 0xf09085ff, 0x9dc88fff, 0xd9bf83ff, 0x91b6e8ff, 0xc5a0dcff, 0x89c8caff, 0xddddddff,
    0xbbbbbbff, 0xffaca0ff, 0xb7de9fff, 0xead59bff, 0xb0caffff, 0xdcbce8ff, 0xa1dee0ff, 0xeeeeeeff,
];

static ANSI_DARK_RGBA: LazyLock<[Rgba; 16]> = LazyLock::new(|| ANSI_DARK.map(rgba));
static ANSI_LIGHT_RGBA: LazyLock<[Rgba; 16]> = LazyLock::new(|| ANSI_LIGHT.map(rgba));

pub(crate) fn terminal_ansi(index: u8) -> Option<Rgba> {
    let table = if appearance().is_dark() {
        &*ANSI_DARK_RGBA
    } else {
        &*ANSI_LIGHT_RGBA
    };
    table.get(usize::from(index)).copied()
}

pub(crate) fn terminal_ansi_rgb(index: u8) -> Option<(u8, u8, u8)> {
    let table = if appearance().is_dark() {
        &ANSI_DARK
    } else {
        &ANSI_LIGHT
    };
    table.get(usize::from(index)).map(|&hex| {
        (
            ((hex >> 24) & 0xff) as u8,
            ((hex >> 16) & 0xff) as u8,
            ((hex >> 8) & 0xff) as u8,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f32 {
        let c = rgba(color);
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    #[test]
    fn workbench_text_and_focus_remain_readable_in_every_appearance() {
        let contrast = |a, b| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for appearance in Appearance::ALL {
            let p = appearance.raw();
            let dark = appearance.is_dark();
            let panel_lift = if dark { p.chrome } else { 0xffffffff };
            let ignored = blend(
                p.floor,
                p.bone,
                if dark {
                    IGNORED_WEIGHT_DARK
                } else {
                    IGNORED_WEIGHT_LIGHT
                },
            );
            let diff_added_emph = blend(p.diff_added, p.success, DIFF_EMPHASIS_WEIGHT);
            let diff_removed_emph = blend(p.error_wash, p.error, DIFF_EMPHASIS_WEIGHT);

            for bg in [p.canvas, p.floor, panel_lift, p.panel_hover, p.selection] {
                assert!(contrast(p.bone, bg) >= 4.5, "{appearance:?}");
                assert!(contrast(p.ash, bg) >= 4.5, "{appearance:?}");
                assert!(contrast(p.focus, bg) >= 3.0, "{appearance:?}");
            }
            for accent in [p.focus, p.accent_hover, p.accent_pressed] {
                assert!(contrast(p.on_accent, accent) >= 4.5, "{appearance:?}");
            }
            let muted_diff_min = if dark { 4.5 } else { 3.0 };
            for bg in [p.diff_added, p.error_wash, p.chrome] {
                assert!(contrast(p.bone, bg) >= 4.5, "{appearance:?}");
                assert!(contrast(p.ash, bg) >= muted_diff_min, "{appearance:?}");
            }
            for (row, emph) in [
                (p.diff_added, diff_added_emph),
                (p.error_wash, diff_removed_emph),
            ] {
                assert!(contrast(p.bone, emph) >= 4.5, "{appearance:?}");
                assert!(contrast(p.ash, emph) >= 3.0, "{appearance:?}");
                assert!(contrast(emph, row) > 1.0, "{appearance:?}");
            }
            assert!(contrast(p.error, p.error_wash) >= 4.5, "{appearance:?}");
            assert!(contrast(p.success, p.diff_added) >= 4.5, "{appearance:?}");
            for bg in [p.canvas, p.floor, p.panel_hover, p.selection] {
                assert!(contrast(p.modified, bg) >= 4.5, "{appearance:?}");
            }
            let (ga, gm) = if dark {
                (GIT_DARK_ADDED, GIT_DARK_MODIFIED)
            } else {
                (GIT_LIGHT_ADDED, GIT_LIGHT_MODIFIED)
            };
            for bg in [p.floor, p.panel_hover, p.selection] {
                for c in [ga, gm] {
                    assert!(contrast(c, bg) >= 4.5, "{appearance:?}");
                }
            }
            for bg in [p.floor, p.panel_hover] {
                assert!(contrast(ignored, bg) >= 3.0, "{appearance:?}");
                assert!(contrast(ignored, bg) < contrast(p.ash, bg));
            }
            for color in if dark { ANSI_DARK } else { ANSI_LIGHT } {
                assert!(
                    contrast(color, p.canvas) >= 4.5,
                    "{appearance:?}: {color:08x}"
                );
            }
        }
    }
}
