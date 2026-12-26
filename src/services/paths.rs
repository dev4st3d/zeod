//! Display, config, and shell paths without Windows canonicalization prefixes.

use std::env;
use std::path::{Path, PathBuf};

pub(crate) fn settings_path() -> PathBuf {
    env::var_os("ZEOD_SETTINGS_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("APPDATA").map(|r| PathBuf::from(r).join("Zeod").join("settings.json"))
        })
        .or_else(|| {
            env::var_os("XDG_CONFIG_HOME")
                .map(|r| PathBuf::from(r).join("zeod").join("settings.json"))
        })
        .or_else(|| {
            env::var_os("HOME").map(|r| {
                PathBuf::from(r)
                    .join(".config")
                    .join("zeod")
                    .join("settings.json")
            })
        })
        .unwrap_or_else(|| PathBuf::from("settings.json"))
}

pub(crate) fn without_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

#[cfg(windows)]
fn normalized_bytes(path: &Path) -> (&[u8], bool) {
    let bytes = path.as_os_str().as_encoded_bytes();
    if let Some(rest) = bytes.strip_prefix(br"\\?\UNC\") {
        (rest, true)
    } else if let Some(rest) = bytes.strip_prefix(br"\\?\") {
        (rest, false)
    } else if let Some(rest) = bytes.strip_prefix(br"\\") {
        (rest, true)
    } else {
        (bytes, false)
    }
}

/// Compare two paths for identity, ignoring Windows `\\?\` prefixes and ASCII case.
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        let (left_bytes, left_unc) = normalized_bytes(left);
        let (right_bytes, right_unc) = normalized_bytes(right);
        left_unc == right_unc && left_bytes.eq_ignore_ascii_case(right_bytes)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_paths_are_unchanged() {
        let path = Path::new("synthetic/project");
        assert_eq!(without_windows_verbatim_prefix(path), path);
        assert!(same_path(path, path));
    }

    #[cfg(windows)]
    #[test]
    fn canonical_drive_and_unc_paths_keep_their_shell_form() {
        assert_eq!(
            without_windows_verbatim_prefix(Path::new(r"\\?\C:\synthetic\workspace")),
            PathBuf::from(r"C:\synthetic\workspace")
        );
        assert_eq!(
            without_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\workspace")),
            PathBuf::from(r"\\server\share\workspace")
        );
        assert!(same_path(
            Path::new(r"\\?\C:\Synthetic\Workspace"),
            Path::new(r"c:\synthetic\workspace")
        ));
        assert!(same_path(
            Path::new(r"\\?\UNC\Server\Share\Workspace"),
            Path::new(r"\\server\share\workspace")
        ));
        assert!(!same_path(
            Path::new(r"C:\synthetic\a"),
            Path::new(r"C:\synthetic\b")
        ));
    }
}
