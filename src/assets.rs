use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../assets/icons/", $name))),)*
        ];
    };
}

// Kept in strict ASCII ascending order for binary_search_by_key (verified by test).
icons!(
    "agent-diamond.svg",
    "agent-nodes.svg",
    "agent-ring.svg",
    "agent-tiles.svg",
    "antigravity.svg",
    "arrow-down.svg",
    "arrow-up.svg",
    "branch.svg",
    "case-sensitive.svg",
    "check.svg",
    "checklist.svg",
    "chevron-down.svg",
    "chevron-left.svg",
    "chevron-right.svg",
    "chevron-up.svg",
    "circle-x.svg",
    "close.svg",
    "codex.svg",
    "cog.svg",
    "collapse-all.svg",
    "copy.svg",
    "diff.svg",
    "expand.svg",
    "external.svg",
    "file-code.svg",
    "file.svg",
    "files.svg",
    "folder-open.svg",
    "folder.svg",
    "history.svg",
    "image.svg",
    "info.svg",
    "inspector.svg",
    "link.svg",
    "minus.svg",
    "moon.svg",
    "overflow.svg",
    "paperclip.svg",
    "pencil.svg",
    "plus.svg",
    "projects.svg",
    "queue-return.svg",
    "refresh.svg",
    "replace.svg",
    "search.svg",
    "sessions.svg",
    "shield.svg",
    "sidebar.svg",
    "stop-square.svg",
    "sun.svg",
    "terminal.svg",
    "trash.svg",
    "undo.svg",
    "whitespace.svg",
    "window-close.svg",
    "window-max.svg",
    "window-min.svg",
);

pub(crate) struct Assets;

#[derive(serde::Deserialize)]
struct DirPaths {
    collapsed: Option<String>,
    expanded: Option<String>,
}

#[derive(serde::Deserialize)]
struct FileIcon {
    path: String,
}

#[derive(serde::Deserialize)]
struct RawTheme {
    directory_icons: DirPaths,
    #[serde(default)]
    named_directory_icons: HashMap<String, DirPaths>,
    #[serde(default)]
    file_stems: HashMap<String, String>,
    #[serde(default)]
    file_suffixes: HashMap<String, String>,
    #[serde(default)]
    file_icons: HashMap<String, FileIcon>,
}

#[derive(serde::Deserialize)]
struct RawBundle {
    theme: RawTheme,
    icons: HashMap<String, String>,
}

/// Lazily caches formatted asset paths and remapped dark SVGs only for icons actually rendered.
struct CachedIcon {
    light_svg: String,
    dark_svg: OnceLock<String>,
    light_path: OnceLock<SharedString>,
    dark_path: OnceLock<SharedString>,
}

struct CatppuccinStore {
    theme: RawTheme,
    icons: HashMap<String, CachedIcon>,
}

static CATPPUCCIN: LazyLock<CatppuccinStore> = LazyLock::new(|| {
    let raw: RawBundle = serde_json::from_str(include_str!("../assets/catppuccin/latte.json"))
        .expect("bundled Catppuccin icon data must be valid");
    let icons = raw
        .icons
        .into_iter()
        .map(|(k, light_svg)| {
            (
                k,
                CachedIcon {
                    light_svg,
                    dark_svg: OnceLock::new(),
                    light_path: OnceLock::new(),
                    dark_path: OnceLock::new(),
                },
            )
        })
        .collect();
    CatppuccinStore {
        theme: raw.theme,
        icons,
    }
});

/// Single-pass neutral outline remapping for Latte SVGs on dark surfaces.
fn remap_latte_for_dark(svg: &str) -> String {
    let bytes = svg.as_bytes();
    let mut out = String::with_capacity(svg.len());
    let mut i = 0;
    let mut last = 0;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'#' {
            let hex = &bytes[i + 1..i + 7];
            let replacement = if hex.eq_ignore_ascii_case(b"4c4f69") {
                Some("#c6c6c6")
            } else if hex.eq_ignore_ascii_case(b"8c8fa1") {
                Some("#9a9a9a")
            } else {
                None
            };
            if let Some(rep) = replacement {
                out.push_str(&svg[last..i]);
                out.push_str(rep);
                i += 7;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last == 0 {
        return svg.to_owned();
    }
    out.push_str(&svg[last..]);
    out
}

pub(crate) fn project_icon(path: &Path, directory: bool, expanded: bool) -> SharedString {
    let store = &*CATPPUCCIN;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let icon_key: Option<&str> = if directory {
        fn pick(d: &DirPaths, expanded: bool) -> Option<&str> {
            if expanded {
                d.expanded.as_deref()
            } else {
                d.collapsed.as_deref()
            }
        }
        store
            .theme
            .named_directory_icons
            .get(name)
            .and_then(|d| pick(d, expanded))
            .or_else(|| pick(&store.theme.directory_icons, expanded))
    } else {
        let stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or(name);
        let mut key = store
            .theme
            .file_stems
            .get(name)
            .or_else(|| store.theme.file_stems.get(stem));
        let mut suffix = name;
        while key.is_none() {
            key = store.theme.file_suffixes.get(suffix);
            let Some((_, rest)) = suffix.split_once('.') else {
                break;
            };
            suffix = rest;
        }
        key.and_then(|k| store.theme.file_icons.get(k))
            .map(|f| f.path.as_str())
    };
    let Some(icon_key) = icon_key else {
        return SharedString::new_static("icons/file.svg");
    };
    let Some(entry) = store.icons.get(icon_key) else {
        return SharedString::new_static("icons/file.svg");
    };
    if crate::theme::appearance().is_dark() {
        entry
            .dark_path
            .get_or_init(|| format!("catppuccin-dark/{icon_key}").into())
            .clone()
    } else {
        entry
            .light_path
            .get_or_init(|| format!("catppuccin/{icon_key}").into())
            .clone()
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(key) = path.strip_prefix("catppuccin-dark/") {
            return Ok(CATPPUCCIN.icons.get(key).map(|e| {
                Cow::Borrowed(
                    e.dark_svg
                        .get_or_init(|| remap_latte_for_dark(&e.light_svg))
                        .as_bytes(),
                )
            }));
        }
        if let Some(key) = path.strip_prefix("catppuccin/") {
            return Ok(CATPPUCCIN
                .icons
                .get(key)
                .map(|e| Cow::Borrowed(e.light_svg.as_bytes())));
        }
        Ok(path
            .strip_prefix("icons/")
            .and_then(|name| ICONS.binary_search_by_key(&name, |&(k, _)| k).ok())
            .map(|idx| Cow::Borrowed(ICONS[idx].1)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if path == "icons" {
            ICONS
                .iter()
                .map(|&(name, _)| SharedString::new_static(name))
                .collect()
        } else {
            Vec::new()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_ui_icon_is_bundled() {
        assert!(
            ICONS.windows(2).all(|w| w[0].0 < w[1].0),
            "ICONS must stay sorted"
        );
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
        let sources: BTreeSet<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "svg"))
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        let bundled: BTreeSet<_> = ICONS.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(sources, bundled, "the asset bundle must include every SVG");
        for name in bundled {
            assert!(Assets.load(&format!("icons/{name}")).unwrap().is_some());
        }
    }
}
