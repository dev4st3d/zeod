//! Default root directory preference and empty project folder creation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};
use super::file_operations;
use super::paths::{same_path, without_windows_verbatim_prefix};

const MAX_DIRECTORY_LEN: usize = 4096;
const MAX_PROJECT_NAME_LEN: usize = 255;

static DEFAULT_PROJECT_ROOT: LazyLock<ProjectRoot> = LazyLock::new(ProjectRoot::default);

/// Root directory where newly created project folders are placed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectRoot {
    pub(crate) directory: Option<PathBuf>,
}

impl Global for ProjectRoot {}

impl ProjectRoot {
    pub(crate) fn global(cx: &App) -> &Self {
        cx.try_global::<Self>().unwrap_or(&DEFAULT_PROJECT_ROOT)
    }

    pub(crate) fn with_directory(path: PathBuf) -> Self {
        Self {
            directory: Some(without_windows_verbatim_prefix(&path)),
        }
    }

    pub(crate) fn is_default(&self) -> bool {
        self.directory.is_none()
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (&self.directory, &other.directory) {
            (None, None) => true,
            (Some(left), Some(right)) => same_path(left, right),
            _ => false,
        }
    }
}

/// Display form of `root` ending with a single path separator for joining a folder name.
pub(crate) fn root_prefix_display(root: &Path) -> String {
    let mut text = root.to_string_lossy().into_owned();
    if !text.ends_with(['\\', '/']) {
        text.push(std::path::MAIN_SEPARATOR);
    }
    text
}

/// Validate a user-supplied project folder name and return its trimmed form.
pub(crate) fn validate_project_name(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter a project name.".into());
    }
    if name.chars().count() > MAX_PROJECT_NAME_LEN {
        return Err("Project name is too long.".into());
    }
    file_operations::named_path(Path::new("."), name)
        .map(|_| name)
        .map_err(|_| {
            "Enter a valid folder name without path separators or reserved characters.".into()
        })
}

/// Structured failure from creating a new empty project folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateProjectError {
    InvalidName(String),
    RootUnavailable(String),
    AlreadyExists(String),
    CreateFailed(String),
}

impl CreateProjectError {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::InvalidName(msg)
            | Self::RootUnavailable(msg)
            | Self::AlreadyExists(msg)
            | Self::CreateFailed(msg) => msg,
        }
    }

    pub(crate) fn is_root_unavailable(&self) -> bool {
        matches!(self, Self::RootUnavailable(_))
    }
}

/// Create a new empty project directory inside `root` without overwriting anything.
pub(crate) fn create_project_folder(
    root: &Path,
    raw_name: &str,
) -> Result<PathBuf, CreateProjectError> {
    let name = validate_project_name(raw_name).map_err(CreateProjectError::InvalidName)?;
    let canonical_root = fs::canonicalize(root).map_err(|_| {
        CreateProjectError::RootUnavailable(
            "The default projects folder is unavailable. Choose another folder in Settings.".into(),
        )
    })?;
    if !canonical_root.is_dir() {
        return Err(CreateProjectError::RootUnavailable(
            "The default projects folder is no longer a folder. Choose another folder in Settings."
                .into(),
        ));
    }
    let target = canonical_root.join(name);
    match fs::create_dir(&target) {
        Ok(()) => {
            let created = fs::canonicalize(&target).unwrap_or(target);
            Ok(without_windows_verbatim_prefix(&created))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(CreateProjectError::AlreadyExists(format!(
                "An item named “{name}” already exists in this folder. Choose another name."
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("Project folder creation permission denied: {error}");
            Err(CreateProjectError::CreateFailed(
                "Permission denied while creating the project folder. Check folder permissions or choose another location in Settings."
                    .into(),
            ))
        }
        Err(error) => {
            eprintln!("Project folder creation failed: {error}");
            Err(CreateProjectError::CreateFailed(
                "The project folder could not be created. Check the name and folder permissions."
                    .into(),
            ))
        }
    }
}

#[derive(Deserialize, Serialize)]
struct StoredProjectRoot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<String>,
}

pub(crate) fn load(path: &Path) -> io::Result<ProjectRoot> {
    let Some(stored) =
        load_versioned_json::<StoredProjectRoot>(path, 1, "Unsupported projects folder version")?
    else {
        return Ok(ProjectRoot::default());
    };
    let directory = match stored.directory {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_DIRECTORY_LEN
                || trimmed.chars().any(char::is_control)
            {
                return Err(invalid_data("Invalid projects folder path"));
            }
            Some(without_windows_verbatim_prefix(Path::new(trimmed)))
        }
    };
    Ok(ProjectRoot { directory })
}

pub(crate) fn save(path: &Path, root: &ProjectRoot) -> io::Result<()> {
    save_versioned_json(
        path,
        1,
        &StoredProjectRoot {
            directory: root
                .directory
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    #[test]
    fn preference_roundtrips_and_preserves_corrupt_storage() {
        let root = TestDir::new("project-root-pref");
        let path = root.join("project-root.json");
        assert_eq!(load(&path).unwrap(), ProjectRoot::default());

        let configured = ProjectRoot::with_directory(root.join("projects"));
        save(&path, &configured).unwrap();
        assert_eq!(load(&path).unwrap(), configured);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);

        save(&path, &ProjectRoot::default()).unwrap();
        assert_eq!(load(&path).unwrap(), ProjectRoot::default());

        for bytes in [
            b"not json".as_slice(),
            br#"{"version":2,"directory":"C:\\Projects"}"#.as_slice(),
            br#"{"version":1,"directory":"   "}"#.as_slice(),
            br#"{"version":1,"directory":"bad\npath"}"#.as_slice(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn project_name_validation_accepts_valid_and_rejects_invalid_names() {
        assert_eq!(validate_project_name("  my-app  "), Ok("my-app"));
        assert_eq!(validate_project_name("My Project 2"), Ok("My Project 2"));
        assert_eq!(validate_project_name(".hidden-repo"), Ok(".hidden-repo"));

        let long_name = "a".repeat(MAX_PROJECT_NAME_LEN + 1);
        for invalid in [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "bad:name",
            "bad?name",
            "trail.",
            "CON",
            "nul.txt",
            "COM1",
            "LPT9",
            "bad\nname",
            long_name.as_str(),
        ] {
            assert!(validate_project_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn create_project_folder_makes_empty_directory_and_guards_collisions() {
        let root = TestDir::new("project-root-create");
        let created = create_project_folder(&root.0, "  demo-app  ").unwrap();
        assert!(created.is_dir());
        assert_eq!(
            created.file_name().and_then(|n| n.to_str()),
            Some("demo-app")
        );
        assert_eq!(fs::read_dir(&created).unwrap().count(), 0);

        // Existing folder is never overwritten.
        fs::write(created.join("keep.txt"), "safe").unwrap();
        assert!(matches!(
            create_project_folder(&root.0, "demo-app"),
            Err(CreateProjectError::AlreadyExists(_))
        ));
        assert_eq!(
            fs::read_to_string(created.join("keep.txt")).unwrap(),
            "safe"
        );

        // Existing file with the same name is also rejected.
        let file = root.join("occupied");
        fs::write(&file, "data").unwrap();
        assert!(matches!(
            create_project_folder(&root.0, "occupied"),
            Err(CreateProjectError::AlreadyExists(_))
        ));

        // Missing or file-typed root directory is reported as unavailable without creating it.
        let missing_root = root.join("does-not-exist");
        assert!(matches!(
            create_project_folder(&missing_root, "fresh"),
            Err(CreateProjectError::RootUnavailable(_))
        ));
        assert!(!missing_root.exists());
        assert!(matches!(
            create_project_folder(&file, "fresh"),
            Err(CreateProjectError::RootUnavailable(_))
        ));

        // Invalid name fails without touching disk.
        assert!(matches!(
            create_project_folder(&root.0, "../escape"),
            Err(CreateProjectError::InvalidName(_))
        ));
    }

    #[test]
    fn root_prefix_display_avoids_duplicate_separators() {
        let with_sep = format!(
            "synthetic{}projects{}",
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        );
        let without_sep = format!("synthetic{}projects", std::path::MAIN_SEPARATOR);
        assert_eq!(root_prefix_display(Path::new(&with_sep)), with_sep);
        assert_eq!(root_prefix_display(Path::new(&without_sep)), with_sep);
    }
}
