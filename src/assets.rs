use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use gpui::{AssetSource, Result, SharedString};

const ICONS: [(&str, &[u8]); 52] = [
    (
        "arrow-down.svg",
        include_bytes!("../assets/icons/arrow-down.svg"),
    ),
    (
        "folder-open.svg",
        include_bytes!("../assets/icons/folder-open.svg"),
    ),
    ("files.svg", include_bytes!("../assets/icons/files.svg")),
    (
        "file-code.svg",
        include_bytes!("../assets/icons/file-code.svg"),
    ),
    (
        "collapse-all.svg",
        include_bytes!("../assets/icons/collapse-all.svg"),
    ),
    (
        "agent-diamond.svg",
        include_bytes!("../assets/icons/agent-diamond.svg"),
    ),
    (
        "agent-nodes.svg",
        include_bytes!("../assets/icons/agent-nodes.svg"),
    ),
    (
        "agent-ring.svg",
        include_bytes!("../assets/icons/agent-ring.svg"),
    ),
    (
        "agent-tiles.svg",
        include_bytes!("../assets/icons/agent-tiles.svg"),
    ),
    (
        "arrow-up.svg",
        include_bytes!("../assets/icons/arrow-up.svg"),
    ),
    ("branch.svg", include_bytes!("../assets/icons/branch.svg")),
    (
        "case-sensitive.svg",
        include_bytes!("../assets/icons/case-sensitive.svg"),
    ),
    ("check.svg", include_bytes!("../assets/icons/check.svg")),
    (
        "checklist.svg",
        include_bytes!("../assets/icons/checklist.svg"),
    ),
    (
        "chevron-down.svg",
        include_bytes!("../assets/icons/chevron-down.svg"),
    ),
    (
        "chevron-left.svg",
        include_bytes!("../assets/icons/chevron-left.svg"),
    ),
    (
        "chevron-right.svg",
        include_bytes!("../assets/icons/chevron-right.svg"),
    ),
    (
        "chevron-up.svg",
        include_bytes!("../assets/icons/chevron-up.svg"),
    ),
    (
        "circle-x.svg",
        include_bytes!("../assets/icons/circle-x.svg"),
    ),
    ("close.svg", include_bytes!("../assets/icons/close.svg")),
    ("cog.svg", include_bytes!("../assets/icons/cog.svg")),
    ("diff.svg", include_bytes!("../assets/icons/diff.svg")),
    ("expand.svg", include_bytes!("../assets/icons/expand.svg")),
    (
        "external.svg",
        include_bytes!("../assets/icons/external.svg"),
    ),
    ("file.svg", include_bytes!("../assets/icons/file.svg")),
    ("folder.svg", include_bytes!("../assets/icons/folder.svg")),
    ("image.svg", include_bytes!("../assets/icons/image.svg")),
    ("info.svg", include_bytes!("../assets/icons/info.svg")),
    (
        "inspector.svg",
        include_bytes!("../assets/icons/inspector.svg"),
    ),
    ("link.svg", include_bytes!("../assets/icons/link.svg")),
    ("minus.svg", include_bytes!("../assets/icons/minus.svg")),
    ("moon.svg", include_bytes!("../assets/icons/moon.svg")),
    (
        "overflow.svg",
        include_bytes!("../assets/icons/overflow.svg"),
    ),
    (
        "paperclip.svg",
        include_bytes!("../assets/icons/paperclip.svg"),
    ),
    ("pencil.svg", include_bytes!("../assets/icons/pencil.svg")),
    ("plus.svg", include_bytes!("../assets/icons/plus.svg")),
    (
        "projects.svg",
        include_bytes!("../assets/icons/projects.svg"),
    ),
    (
        "queue-return.svg",
        include_bytes!("../assets/icons/queue-return.svg"),
    ),
    ("history.svg", include_bytes!("../assets/icons/history.svg")),
    ("refresh.svg", include_bytes!("../assets/icons/refresh.svg")),
    ("replace.svg", include_bytes!("../assets/icons/replace.svg")),
    ("search.svg", include_bytes!("../assets/icons/search.svg")),
    (
        "sessions.svg",
        include_bytes!("../assets/icons/sessions.svg"),
    ),
    ("sidebar.svg", include_bytes!("../assets/icons/sidebar.svg")),
    (
        "stop-square.svg",
        include_bytes!("../assets/icons/stop-square.svg"),
    ),
    ("sun.svg", include_bytes!("../assets/icons/sun.svg")),
    (
        "terminal.svg",
        include_bytes!("../assets/icons/terminal.svg"),
    ),
    ("trash.svg", include_bytes!("../assets/icons/trash.svg")),
    ("undo.svg", include_bytes!("../assets/icons/undo.svg")),
    (
        "window-close.svg",
        include_bytes!("../assets/icons/window-close.svg"),
    ),
    (
        "window-max.svg",
        include_bytes!("../assets/icons/window-max.svg"),
    ),
    (
        "window-min.svg",
        include_bytes!("../assets/icons/window-min.svg"),
    ),
];

static ICON_MAP: LazyLock<HashMap<&'static str, &'static [u8]>> =
    LazyLock::new(|| ICONS.into_iter().collect());

pub(crate) struct Assets;

#[derive(serde::Deserialize)]
struct RawDirIcon {
    collapsed: Option<String>,
    expanded: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawFileIcon {
    path: String,
}

#[derive(serde::Deserialize)]
struct RawTheme {
    directory_icons: RawDirIcon,
    #[serde(default)]
    named_directory_icons: HashMap<String, RawDirIcon>,
    #[serde(default)]
    file_stems: HashMap<String, String>,
    #[serde(default)]
    file_suffixes: HashMap<String, String>,
    #[serde(default)]
    file_icons: HashMap<String, RawFileIcon>,
}

#[derive(serde::Deserialize)]
struct RawBundle {
    theme: RawTheme,
    icons: HashMap<String, String>,
}

/// Pre-formatted asset paths so `project_icon` performs zero allocations per render.
struct IconPair {
    light: SharedString,
    dark: SharedString,
}

impl IconPair {
    fn from_raw(icon: &str) -> Self {
        Self {
            light: format!("catppuccin/{icon}").into(),
            dark: format!("catppuccin-dark/{icon}").into(),
        }
    }

    fn resolve(&self, is_dark: bool) -> SharedString {
        if is_dark {
            self.dark.clone()
        } else {
            self.light.clone()
        }
    }
}

struct DirIcons {
    collapsed: Option<IconPair>,
    expanded: Option<IconPair>,
}

impl DirIcons {
    fn from_raw(raw: RawDirIcon) -> Self {
        Self {
            collapsed: raw.collapsed.as_deref().map(IconPair::from_raw),
            expanded: raw.expanded.as_deref().map(IconPair::from_raw),
        }
    }

    fn get(&self, expanded: bool) -> Option<&IconPair> {
        if expanded {
            self.expanded.as_ref()
        } else {
            self.collapsed.as_ref()
        }
    }
}

struct CatppuccinStore {
    default_dir: DirIcons,
    named_dirs: HashMap<String, DirIcons>,
    file_stems: HashMap<String, String>,
    file_suffixes: HashMap<String, String>,
    file_icons: HashMap<String, IconPair>,
    /// Light SVG paired with a lazily remapped dark SVG so only visible icons are remapped.
    icons: HashMap<String, (String, OnceLock<String>)>,
}

static CATPPUCCIN: LazyLock<CatppuccinStore> = LazyLock::new(|| {
    let raw: RawBundle = serde_json::from_str(include_str!("../assets/catppuccin/latte.json"))
        .expect("bundled Catppuccin icon data must be valid");
    CatppuccinStore {
        default_dir: DirIcons::from_raw(raw.theme.directory_icons),
        named_dirs: raw
            .theme
            .named_directory_icons
            .into_iter()
            .map(|(k, v)| (k, DirIcons::from_raw(v)))
            .collect(),
        file_stems: raw.theme.file_stems,
        file_suffixes: raw.theme.file_suffixes,
        file_icons: raw
            .theme
            .file_icons
            .into_iter()
            .map(|(k, v)| (k, IconPair::from_raw(&v.path)))
            .collect(),
        icons: raw
            .icons
            .into_iter()
            .map(|(k, v)| (k, (v, OnceLock::new())))
            .collect(),
    }
});

// Latte outlines are dark (`#4c4f69`). Remap those neutrals so the same
// accent-colored glyphs stay visible on dark surfaces.
fn remap_latte_for_dark(svg: &str) -> String {
    svg.replace("#4c4f69", "#c6c6c6")
        .replace("#4C4F69", "#c6c6c6")
        .replace("#8c8fa1", "#9a9a9a")
        .replace("#8C8FA1", "#9a9a9a")
}

pub(crate) fn project_icon(path: &Path, directory: bool, expanded: bool) -> SharedString {
    let store = &*CATPPUCCIN;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let pair = if directory {
        store
            .named_dirs
            .get(name)
            .and_then(|dir| dir.get(expanded))
            .or_else(|| store.default_dir.get(expanded))
    } else {
        let stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(name);
        let mut key = store
            .file_stems
            .get(name)
            .or_else(|| store.file_stems.get(stem));
        let mut suffix = name;
        while key.is_none() {
            key = store.file_suffixes.get(suffix);
            let Some((_, rest)) = suffix.split_once('.') else {
                break;
            };
            suffix = rest;
        }
        key.and_then(|key| store.file_icons.get(key))
    };
    pair.map(|pair| pair.resolve(crate::theme::appearance().is_dark()))
        .unwrap_or_else(|| SharedString::new_static("icons/file.svg"))
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(path) = path.strip_prefix("catppuccin-dark/") {
            return Ok(CATPPUCCIN.icons.get(path).map(|(light, dark)| {
                Cow::Borrowed(dark.get_or_init(|| remap_latte_for_dark(light)).as_bytes())
            }));
        }
        if let Some(path) = path.strip_prefix("catppuccin/") {
            return Ok(CATPPUCCIN
                .icons
                .get(path)
                .map(|(light, _)| Cow::Borrowed(light.as_bytes())));
        }
        Ok(path
            .strip_prefix("icons/")
            .and_then(|name| ICON_MAP.get(name).copied())
            .map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if path == "icons" {
            ICONS.iter().map(|(name, _)| (*name).into()).collect()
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
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
        let sources: BTreeSet<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "svg"))
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        let bundled: BTreeSet<_> = ICONS.iter().map(|(name, _)| (*name).to_owned()).collect();
        assert_eq!(bundled.len(), ICONS.len(), "duplicate icon names");
        assert_eq!(sources, bundled, "the asset bundle must include every SVG");
        for name in bundled {
            assert!(Assets.load(&format!("icons/{name}")).unwrap().is_some());
        }
    }
}
