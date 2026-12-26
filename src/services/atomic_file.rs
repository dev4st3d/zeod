//! Replace one app-owned file without ever deleting the last valid destination.
//!
//! A unique sibling avoids temp-name collisions and keeps rename on one volume.
//! Serialization happens before calling this function. Call it on an I/O worker.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "A file destination is required",
        )
    })?;

    let (temporary, mut file) = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(".{}.{}.tmp", std::process::id(), sequence));
        let candidate = parent.join(temporary_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => break (TemporaryFile(candidate), file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary.0, path)?;
    Ok(())
}

pub(crate) fn invalid_data(
    message: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Read and deserialize a JSON file, returning `Ok(None)` when absent.
pub(crate) fn load_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(invalid_data)
}

/// Serialize pretty JSON with a trailing newline and write atomically.
pub(crate) fn save_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(invalid_data)?;
    bytes.push(b'\n');
    write(path, &bytes)
}

#[derive(Deserialize, Serialize)]
struct Versioned<T> {
    version: u32,
    #[serde(flatten)]
    data: T,
}

/// Read a `{ "version": N, ... }` JSON document, validating its schema version.
pub(crate) fn load_versioned_json<T: DeserializeOwned>(
    path: &Path,
    expected_version: u32,
    unsupported_message: &str,
) -> io::Result<Option<T>> {
    let Some(stored) = load_json::<Versioned<T>>(path)? else {
        return Ok(None);
    };
    if stored.version != expected_version {
        return Err(invalid_data(unsupported_message));
    }
    Ok(Some(stored.data))
}

/// Write a `{ "version": N, ... }` JSON document atomically.
pub(crate) fn save_versioned_json<T: Serialize>(
    path: &Path,
    version: u32,
    data: &T,
) -> io::Result<()> {
    save_json(path, &Versioned { version, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    #[test]
    fn replacement_is_complete_and_leaves_no_temporary_file() {
        let root = TestDir::new("atomic-replace");
        let path = root.join("settings.json");
        write(&path, b"old").unwrap();
        write(&path, b"new and longer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new and longer");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn failed_replacement_does_not_destroy_existing_destination() {
        let root = TestDir::new("atomic-failure");
        let path = root.join("occupied");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("valuable"), b"keep").unwrap();
        assert!(write(&path, b"replacement").is_err());
        assert_eq!(fs::read(path.join("valuable")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn concurrent_writes_never_share_a_temporary_name() {
        let root = TestDir::new("atomic-concurrent");
        let path = root.join("projects.json");
        std::thread::scope(|scope| {
            for value in 0..8_u8 {
                let path = &path;
                scope.spawn(move || {
                    let _ = write(path, &vec![value; 16_384]);
                });
            }
        });
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 16_384);
        assert!(bytes.iter().all(|byte| *byte == bytes[0]));
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }
}
