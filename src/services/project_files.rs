//! Worker-side project browsing, image snapshots, and explicit, conflict-checked text saves.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(crate) const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_IMAGE_PIXELS: u64 = 50_000_000;
const MAX_DIRECTORY_ENTRIES: usize = 2_000;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectoryEntry {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) is_dir: bool,
    pub(crate) is_symlink: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectoryListing {
    pub(crate) entries: Vec<DirectoryEntry>,
    pub(crate) truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEnding {
    Lf,
    CrLf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileSnapshot {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) baseline: Vec<u8>,
    pub(crate) line_ending: LineEnding,
    pub(crate) bom: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
}

impl ImageKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
        }
    }

    fn from_extension(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::Webp),
            "bmp" => Some(Self::Bmp),
            "tif" | "tiff" => Some(Self::Tiff),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageSnapshot {
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
    pub(crate) format: ImageKind,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
}

pub(crate) fn is_image_path(path: &Path) -> bool {
    ImageKind::from_extension(path).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileError {
    Unavailable,
    OutsideProject,
    NotFile,
    NotDirectory,
    NotText,
    NotImage,
    TooLarge,
    ImageTooLarge,
    ReadOnly,
    Conflict,
    SaveFailed,
    RecoveryBackup(PathBuf),
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "Could not open this path. Check that it is available and readable.",
            Self::OutsideProject => "This link points outside the project. Open its folder as a project first.",
            Self::NotFile => "This path is not a regular file.",
            Self::NotDirectory => "This folder cannot be expanded.",
            Self::NotText => "This file is binary or is not UTF-8 text.",
            Self::NotImage => "This file is not a supported PNG, JPEG, GIF, WebP, BMP, or TIFF image.",
            Self::TooLarge => "This file exceeds the 2 MiB editor limit. Open it in another editor.",
            Self::ImageTooLarge => "This image exceeds the viewer limit (32 MiB, or 50 megapixels).",
            Self::ReadOnly => "This file is read-only. Change its permissions before saving.",
            Self::Conflict => "This file changed on disk. Reopen it before saving your changes.",
            Self::SaveFailed => "Could not save this file. Your edits are still open; check folder permissions and retry.",
            Self::RecoveryBackup(path) => return write!(
                formatter,
                "The save could not finish. Keep your edits open; the original file's recovery copy is at {}.",
                path.display()
            ),
        })
    }
}

impl std::error::Error for FileError {}

fn confined_in(canonical_root: &Path, path: &Path) -> Result<PathBuf, FileError> {
    let path = fs::canonicalize(path).map_err(|_| FileError::Unavailable)?;
    if !path.starts_with(canonical_root) {
        return Err(FileError::OutsideProject);
    }
    Ok(path)
}

fn confined_path(root: &Path, path: &Path) -> Result<PathBuf, FileError> {
    confined_in(
        &fs::canonicalize(root).map_err(|_| FileError::Unavailable)?,
        path,
    )
}

fn read_directory_raw(path: &Path) -> Result<(Vec<(DirectoryEntry, String)>, bool), FileError> {
    let directory = fs::read_dir(path).map_err(|_| FileError::Unavailable)?;
    let (mut keyed, mut truncated) = (Vec::new(), false);
    for entry in directory {
        if keyed.len() == MAX_DIRECTORY_ENTRIES {
            truncated = true;
            break;
        }
        let entry = entry.map_err(|_| FileError::Unavailable)?;
        let kind = entry.file_type().map_err(|_| FileError::Unavailable)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_lowercase();
        keyed.push((
            DirectoryEntry {
                path: super::paths::without_windows_verbatim_prefix(&entry.path()),
                name,
                is_dir: kind.is_dir() && !kind.is_symlink(),
                is_symlink: kind.is_symlink(),
            },
            lower,
        ));
    }
    Ok((keyed, truncated))
}

fn sort_keyed(keyed: &mut [(DirectoryEntry, String)]) {
    keyed.sort_by(|(l, ll), (r, rl)| {
        r.is_dir
            .cmp(&l.is_dir)
            .then_with(|| ll.cmp(rl))
            .then_with(|| l.name.cmp(&r.name))
    });
}

fn list_directory_in(canonical_root: &Path, path: &Path) -> Result<DirectoryListing, FileError> {
    let meta = fs::symlink_metadata(path).map_err(|_| FileError::Unavailable)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(FileError::NotDirectory);
    }
    let (mut keyed, truncated) = read_directory_raw(&confined_in(canonical_root, path)?)?;
    sort_keyed(&mut keyed);
    Ok(DirectoryListing {
        entries: keyed.into_iter().map(|(e, _)| e).collect(),
        truncated,
    })
}

#[cfg(test)]
pub(crate) fn list_directory(root: &Path, path: &Path) -> Result<DirectoryListing, FileError> {
    list_directory_in(
        &fs::canonicalize(root).map_err(|_| FileError::Unavailable)?,
        path,
    )
}

/// Canonicalizes `root` once and reads every requested directory in a single worker pass.
pub(crate) fn list_directories_batch(
    root: &Path,
    paths: &[PathBuf],
) -> Vec<(PathBuf, Result<DirectoryListing, FileError>)> {
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return paths
            .iter()
            .map(|p| (p.clone(), Err(FileError::Unavailable)))
            .collect();
    };
    paths
        .iter()
        .map(|p| (p.clone(), list_directory_in(&canonical_root, p)))
        .collect()
}

pub(crate) fn project_kind(root: &Path) -> Option<&'static str> {
    if root.join("Cargo.toml").is_file() {
        return Some("Rust");
    }
    if root.join("artisan").is_file() {
        return Some("Laravel");
    }
    if let Ok(bytes) = read_bounded(&root.join("package.json"))
        && let Ok(pkg) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        return Some(
            if pkg
                .get("dependencies")
                .and_then(|d| d.get("expo"))
                .is_some()
            {
                "Expo"
            } else {
                "JavaScript"
            },
        );
    }
    if root.join("pyproject.toml").is_file() {
        return Some("Python");
    }
    if root.join("go.mod").is_file() {
        return Some("Go");
    }
    None
}

fn should_skip_filter_dir(lower_name: &str, query: &str) -> bool {
    const IGNORED: &[&str] = &[
        ".git",
        "target",
        "node_modules",
        ".next",
        "__pycache__",
        ".venv",
    ];
    IGNORED
        .iter()
        .any(|dir| lower_name == *dir && !query.contains(dir))
}

/// Unsorted BFS filename search that sorts only retained children at the end.
pub(crate) fn filter_files(
    root: &Path,
    query: &str,
    cancel: &AtomicBool,
) -> Result<DirectoryListing, FileError> {
    let meta = fs::symlink_metadata(root).map_err(|_| FileError::Unavailable)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(FileError::NotDirectory);
    }
    let display_root = super::paths::without_windows_verbatim_prefix(&confined_path(root, root)?);
    let query = query.trim().to_lowercase().replace('\\', "/");
    let mut pending = VecDeque::from([(display_root.clone(), String::new())]);
    let (mut directories, mut retained) = (HashMap::new(), HashSet::new());
    let (mut visited, mut matches, mut truncated) = (0, 0, false);
    while let Some((path, prefix)) = pending.pop_front() {
        if cancel.load(Ordering::Acquire) {
            return Ok(DirectoryListing {
                entries: Vec::new(),
                truncated: false,
            });
        }
        let (keyed, dir_truncated) = match read_directory_raw(&path) {
            Ok(raw) => raw,
            Err(error) if path == display_root => return Err(error),
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        truncated |= dir_truncated;
        for (entry, lower) in &keyed {
            visited += 1;
            if visited > 20_000 || matches >= MAX_DIRECTORY_ENTRIES {
                truncated = true;
                break;
            }
            let rel_lower = if prefix.is_empty() {
                Cow::Borrowed(lower.as_str())
            } else {
                let mut combined = String::with_capacity(prefix.len() + 1 + lower.len());
                combined.push_str(&prefix);
                combined.push('/');
                combined.push_str(lower);
                Cow::Owned(combined)
            };
            if rel_lower.contains(&query) {
                matches += 1;
                let mut ancestor = Some(entry.path.as_path());
                while let Some(dir) = ancestor {
                    if dir == display_root || !retained.insert(dir.to_path_buf()) {
                        break;
                    }
                    ancestor = dir.parent();
                }
            }
            if entry.is_dir && !entry.is_symlink && !should_skip_filter_dir(lower, &query) {
                pending.push_back((entry.path.clone(), rel_lower.into_owned()));
            }
        }
        directories.insert(path, keyed);
        if visited > 20_000 || matches >= MAX_DIRECTORY_ENTRIES {
            break;
        }
    }
    fn append(
        path: &Path,
        directories: &mut HashMap<PathBuf, Vec<(DirectoryEntry, String)>>,
        retained: &HashSet<PathBuf>,
        output: &mut Vec<DirectoryEntry>,
    ) {
        let Some(mut entries) = directories.remove(path) else {
            return;
        };
        entries.retain(|(entry, _)| retained.contains(&entry.path));
        sort_keyed(&mut entries);
        for (entry, _) in entries {
            let child = entry.is_dir.then(|| entry.path.clone());
            output.push(entry);
            if let Some(child) = child {
                append(&child, directories, retained, output);
            }
        }
    }
    let mut entries = Vec::with_capacity(retained.len());
    append(&display_root, &mut directories, &retained, &mut entries);
    Ok(DirectoryListing { entries, truncated })
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, FileError> {
    read_limited(path, MAX_TEXT_BYTES, FileError::TooLarge)
}

fn read_limited(path: &Path, max_bytes: usize, too_large: FileError) -> Result<Vec<u8>, FileError> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(_) => {
            return Err(if fs::metadata(path).is_ok_and(|m| !m.is_file()) {
                FileError::NotFile
            } else {
                FileError::Unavailable
            });
        }
    };
    let meta = file.metadata().map_err(|_| FileError::Unavailable)?;
    if !meta.is_file() {
        return Err(FileError::NotFile);
    }
    if meta.len() > max_bytes as u64 {
        return Err(too_large);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FileError::Unavailable)?;
    if bytes.len() > max_bytes {
        return Err(too_large);
    }
    Ok(bytes)
}

pub(crate) fn load_image_file(root: &Path, path: &Path) -> Result<ImageSnapshot, FileError> {
    let path = confined_path(root, path)?;
    let bytes = read_limited(&path, MAX_IMAGE_BYTES, FileError::ImageTooLarge)?;
    let Some(format) = (!bytes.is_empty()).then(|| detect_image(&bytes)).flatten() else {
        return Err(FileError::NotImage);
    };
    let (width, height) = match image_dimensions(&bytes, format) {
        Some((w, h)) => {
            if w == 0 || h == 0 || u64::from(w).saturating_mul(u64::from(h)) > MAX_IMAGE_PIXELS {
                return Err(FileError::ImageTooLarge);
            }
            (Some(w), Some(h))
        }
        None => (None, None),
    };
    Ok(ImageSnapshot {
        path: super::paths::without_windows_verbatim_prefix(&path),
        bytes,
        format,
        width,
        height,
    })
}

fn detect_image(b: &[u8]) -> Option<ImageKind> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageKind::Png)
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageKind::Jpeg)
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some(ImageKind::Gif)
    } else if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        Some(ImageKind::Webp)
    } else if b.starts_with(b"BM") {
        Some(ImageKind::Bmp)
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        Some(ImageKind::Tiff)
    } else {
        None
    }
}

fn image_dimensions(b: &[u8], format: ImageKind) -> Option<(u32, u32)> {
    match format {
        ImageKind::Png => (b.len() >= 24 && &b[12..16] == b"IHDR").then(|| {
            (
                u32::from_be_bytes(b[16..20].try_into().unwrap()),
                u32::from_be_bytes(b[20..24].try_into().unwrap()),
            )
        }),
        ImageKind::Jpeg => jpeg_dimensions(b),
        ImageKind::Gif => (b.len() >= 10).then(|| {
            (
                u16::from_le_bytes([b[6], b[7]]) as u32,
                u16::from_le_bytes([b[8], b[9]]) as u32,
            )
        }),
        ImageKind::Webp => webp_dimensions(b),
        ImageKind::Bmp => (b.len() >= 26)
            .then(|| {
                let w = i32::from_le_bytes(b[18..22].try_into().unwrap());
                let h = i32::from_le_bytes(b[22..26].try_into().unwrap());
                (w > 0).then_some((w as u32, h.unsigned_abs()))
            })
            .flatten(),
        ImageKind::Tiff => None,
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 1 >= bytes.len() {
            return None;
        }
        let len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if len < 2 || i + len > bytes.len() {
            return None;
        }
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) && len >= 7 {
            return Some((
                u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32,
                u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32,
            ));
        }
        i += len;
    }
    None
}

fn webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 30 || !b.starts_with(b"RIFF") || &b[8..12] != b"WEBP" {
        return None;
    }
    match &b[12..16] {
        b"VP8X" => Some((
            1 + u32::from_le_bytes([b[24], b[25], b[26], 0]),
            1 + u32::from_le_bytes([b[27], b[28], b[29], 0]),
        )),
        b"VP8 " if b[23..26] == [0x9D, 0x01, 0x2A] => Some((
            u16::from_le_bytes([b[26], b[27]]) as u32 & 0x3FFF,
            u16::from_le_bytes([b[28], b[29]]) as u32 & 0x3FFF,
        )),
        b"VP8L" if b[20] == 0x2F => {
            let bits = u32::from_le_bytes(b[21..25].try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        _ => None,
    }
}

fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn snapshot(path: PathBuf, bytes: Vec<u8>) -> Result<FileSnapshot, FileError> {
    let bom = bytes.starts_with(b"\xef\xbb\xbf");
    let text = std::str::from_utf8(if bom { &bytes[3..] } else { &bytes })
        .map_err(|_| FileError::NotText)?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))
    {
        return Err(FileError::NotText);
    }
    let line_ending = text.find('\n').map_or(LineEnding::Lf, |i| {
        if i > 0 && text.as_bytes()[i - 1] == b'\r' {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        }
    });
    let normalized = normalize_newlines(text).into_owned();
    Ok(FileSnapshot {
        path: super::paths::without_windows_verbatim_prefix(&path),
        text: normalized,
        baseline: bytes,
        line_ending,
        bom,
    })
}

pub(crate) fn load_text_file(root: &Path, path: &Path) -> Result<FileSnapshot, FileError> {
    let path = confined_path(root, path)?;
    snapshot(path.clone(), read_bounded(&path)?)
}

fn encode_text(previous: &FileSnapshot, text: &str) -> Result<Vec<u8>, FileError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(FileError::TooLarge);
    }
    let normalized = normalize_newlines(text);
    if normalized.as_ref() == previous.text {
        return Ok(previous.baseline.clone());
    }
    let mut bytes = Vec::with_capacity(normalized.len().min(MAX_TEXT_BYTES));
    if previous.bom {
        bytes.extend_from_slice(b"\xef\xbb\xbf");
    }
    let mut separators = previous
        .baseline
        .iter()
        .enumerate()
        .filter(|&(_, b)| *b == b'\n')
        .map(|(i, _)| {
            if i > 0 && previous.baseline[i - 1] == b'\r' {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            }
        });
    for byte in normalized.bytes() {
        if byte == b'\n' && separators.next().unwrap_or(previous.line_ending) == LineEnding::CrLf {
            bytes.push(b'\r');
        }
        bytes.push(byte);
        if bytes.len() > MAX_TEXT_BYTES {
            return Err(FileError::TooLarge);
        }
    }
    Ok(bytes)
}

struct TemporaryFile {
    path: PathBuf,
    remove_on_drop: bool,
}
impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_temp_file(
    destination: &Path,
    suffix: &str,
) -> Result<(TemporaryFile, fs::File), FileError> {
    let parent = destination.parent().ok_or(FileError::SaveFailed)?;
    let filename = destination.file_name().ok_or(FileError::SaveFailed)?;
    loop {
        let mut name = filename.to_os_string();
        name.push(format!(
            ".zeod-{}-{}.{suffix}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let candidate = parent.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                return Ok((
                    TemporaryFile {
                        path: candidate,
                        remove_on_drop: true,
                    },
                    file,
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(FileError::SaveFailed),
        }
    }
}

#[cfg(windows)]
fn replace_preserving_permissions(
    replacement: &Path,
    destination: &Path,
    baseline: &[u8],
) -> Result<(), FileError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide = |path: &Path| -> Result<Vec<u16>, FileError> {
        let mut encoded: Vec<u16> = path.as_os_str().encode_wide().collect();
        if encoded.contains(&0) {
            return Err(FileError::SaveFailed);
        }
        encoded.push(0);
        Ok(encoded)
    };
    let (replacement_wide, destination_wide) = (wide(replacement)?, wide(destination)?);
    let (mut backup, file) = create_temp_file(destination, "backup")?;
    drop(file);
    let backup_wide = wide(&backup.path)?;
    if read_bounded(destination)? != baseline {
        return Err(FileError::Conflict);
    }
    // SAFETY: NUL-terminated wide buffers live for the call; flags=0 preserves ACLs/attributes.
    let replaced = unsafe {
        ReplaceFileW(
            destination_wide.as_ptr(),
            replacement_wide.as_ptr(),
            backup_wide.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced != 0 {
        return Ok(());
    }
    if read_bounded(destination).is_ok_and(|b| b == baseline) {
        return Err(FileError::SaveFailed);
    }
    if read_bounded(&backup.path).is_ok_and(|b| b == baseline)
        && fs::hard_link(&backup.path, destination).is_ok()
    {
        return Err(FileError::SaveFailed);
    }
    backup.remove_on_drop = false;
    Err(FileError::RecoveryBackup(
        super::paths::without_windows_verbatim_prefix(&backup.path),
    ))
}

pub(crate) fn save_text_file(
    root: &Path,
    previous: &FileSnapshot,
    text: &str,
) -> Result<FileSnapshot, FileError> {
    let path = confined_path(root, &previous.path)?;
    if read_bounded(&path)? != previous.baseline {
        return Err(FileError::Conflict);
    }
    let updated = snapshot(path.clone(), encode_text(previous, text)?)?;
    if updated.baseline == previous.baseline {
        return Ok(updated);
    }
    let meta = fs::metadata(&path).map_err(|_| FileError::Unavailable)?;
    if meta.permissions().readonly() {
        return Err(FileError::ReadOnly);
    }
    let (temporary, mut file) = create_temp_file(&path, "tmp")?;
    file.write_all(&updated.baseline)
        .map_err(|_| FileError::SaveFailed)?;
    file.sync_all().map_err(|_| FileError::SaveFailed)?;
    file.set_permissions(meta.permissions())
        .map_err(|_| FileError::SaveFailed)?;
    drop(file);
    #[cfg(windows)]
    replace_preserving_permissions(&temporary.path, &path, &previous.baseline)?;
    #[cfg(not(windows))]
    {
        if read_bounded(&path)? != previous.baseline {
            return Err(FileError::Conflict);
        }
        fs::rename(&temporary.path, &path).map_err(|_| FileError::SaveFailed)?;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "zeod-files-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn filename_filter_keeps_nested_ancestors_and_handles_cancellation() {
        let directory = TestDirectory::new();
        let root = super::super::paths::without_windows_verbatim_prefix(&directory.0);
        fs::create_dir_all(root.join("src/views")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("src/views/terminal.rs"), "fixture").unwrap();
        fs::write(root.join("src/views/project.rs"), "fixture").unwrap();
        fs::write(root.join("docs/guide.md"), "fixture").unwrap();
        let cancel = AtomicBool::new(false);
        let listing = filter_files(&root, "terminal.rs", &cancel).unwrap();
        let names: Vec<_> = listing
            .entries
            .iter()
            .map(|e| {
                e.path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(names, ["src", "src/views", "src/views/terminal.rs"]);
        assert!(!listing.truncated);
        assert!(
            filter_files(&root, "no-match", &cancel)
                .unwrap()
                .entries
                .is_empty()
        );
        cancel.store(true, Ordering::Release);
        assert!(
            filter_files(&root, "terminal", &cancel)
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn directory_listing_sorts_folders_first_and_caps_large_directories() {
        let root = TestDirectory::new();
        fs::write(root.0.join("a.txt"), b"a").unwrap();
        fs::create_dir(root.0.join("z-folder")).unwrap();
        fs::create_dir(root.0.join("B-folder")).unwrap();
        let listing = list_directory(&root.0, &root.0).unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            ["B-folder", "z-folder", "a.txt"]
        );
        assert!(!listing.truncated && listing.entries.iter().all(|e| e.path.is_absolute()));
        for i in 0..MAX_DIRECTORY_ENTRIES {
            fs::write(root.0.join(format!("extra-{i}")), b"").unwrap();
        }
        let listing = list_directory(&root.0, &root.0).unwrap();
        assert_eq!(
            (listing.entries.len(), listing.truncated),
            (MAX_DIRECTORY_ENTRIES, true)
        );
    }

    #[test]
    fn utf8_bom_crlf_and_permissions_survive_save() {
        let root = TestDirectory::new();
        let path = root.0.join("text.txt");
        fs::write(&path, b"\xef\xbb\xbfone\r\ntwo\r\n").unwrap();
        let orig = load_text_file(&root.0, &path).unwrap();
        assert_eq!(
            (orig.text.as_str(), orig.bom, orig.line_ending),
            ("one\ntwo\n", true, LineEnding::CrLf)
        );
        let saved = save_text_file(&root.0, &orig, "one\nchanged\nthree\n").unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            b"\xef\xbb\xbfone\r\nchanged\r\nthree\r\n"
        );
        assert_eq!(
            (saved.text.as_str(), saved.baseline),
            ("one\nchanged\nthree\n", fs::read(&path).unwrap())
        );
        assert!(!fs::metadata(&path).unwrap().permissions().readonly());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn disk_changes_prevent_save_and_keep_both_versions_available() {
        let root = TestDirectory::new();
        let path = root.0.join("text.txt");
        fs::write(&path, b"original\n").unwrap();
        let orig = load_text_file(&root.0, &path).unwrap();
        fs::write(&path, b"external\n").unwrap();
        assert_eq!(
            save_text_file(&root.0, &orig, "my edit\n"),
            Err(FileError::Conflict)
        );
        assert_eq!(
            (fs::read(path).unwrap(), orig.text.as_str()),
            (b"external\n".to_vec(), "original\n")
        );
    }

    #[test]
    fn binary_invalid_utf8_and_large_files_are_rejected() {
        let root = TestDirectory::new();
        let path = root.0.join("file");
        for content in [b"zero\0byte".as_slice(), b"\xff\xfe"] {
            fs::write(&path, content).unwrap();
            assert_eq!(load_text_file(&root.0, &path), Err(FileError::NotText));
        }
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_TEXT_BYTES as u64 + 1)
            .unwrap();
        assert_eq!(load_text_file(&root.0, &path), Err(FileError::TooLarge));
    }

    #[test]
    fn image_paths_cover_supported_raster_extensions() {
        for ok in ["photo.PNG", "a.JPEG", r"C:\assets\icon.webp", "tile.tif"] {
            assert!(is_image_path(Path::new(ok)));
        }
        for bad in ["icon.svg", "notes.txt", "archive.tar.gz"] {
            assert!(!is_image_path(Path::new(bad)));
        }
    }

    #[test]
    fn image_loader_reads_headers_and_rejects_unsupported_or_oversized_files() {
        let root = TestDirectory::new();
        let png = root.0.join("pixel.png");
        fs::write(&png, TINY_PNG).unwrap();
        let loaded = load_image_file(&root.0, &png).unwrap();
        assert_eq!(
            (
                loaded.format,
                loaded.width,
                loaded.height,
                loaded.bytes.as_slice()
            ),
            (ImageKind::Png, Some(1), Some(1), TINY_PNG)
        );

        let jpeg = root.0.join("photo.jpg");
        fs::write(&jpeg, jpeg_sof0(1920, 1080)).unwrap();
        let loaded = load_image_file(&root.0, &jpeg).unwrap();
        assert_eq!(
            (loaded.format, loaded.width, loaded.height),
            (ImageKind::Jpeg, Some(1920), Some(1080))
        );

        let gif = root.0.join("loop.gif");
        let mut gif_bytes = b"GIF89a".to_vec();
        gif_bytes.extend_from_slice(&320u16.to_le_bytes());
        gif_bytes.extend_from_slice(&240u16.to_le_bytes());
        gif_bytes.extend_from_slice(&[0, 0, 0]);
        fs::write(&gif, &gif_bytes).unwrap();
        let loaded = load_image_file(&root.0, &gif).unwrap();
        assert_eq!(
            (loaded.format, loaded.width, loaded.height),
            (ImageKind::Gif, Some(320), Some(240))
        );

        fs::write(root.0.join("notes.png"), b"not an image").unwrap();
        assert_eq!(
            load_image_file(&root.0, &root.0.join("notes.png")),
            Err(FileError::NotImage)
        );

        let huge = root.0.join("huge.jpg");
        fs::write(&huge, jpeg_sof0(10_000, 10_000)).unwrap();
        assert_eq!(
            load_image_file(&root.0, &huge),
            Err(FileError::ImageTooLarge)
        );

        let oversized = root.0.join("oversized.png");
        fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES as u64 + 1)
            .unwrap();
        assert_eq!(
            load_image_file(&root.0, &oversized),
            Err(FileError::ImageTooLarge)
        );

        let outside = TestDirectory::new();
        let foreign = outside.0.join("pixel.png");
        fs::write(&foreign, TINY_PNG).unwrap();
        assert_eq!(
            load_image_file(&root.0, &foreign),
            Err(FileError::OutsideProject)
        );
    }

    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn jpeg_sof0(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
        bytes
    }

    #[test]
    fn mixed_endings_and_missing_final_newline_are_retained() {
        let root = TestDirectory::new();
        let path = root.0.join("text");
        fs::write(&path, b"one\r\ntwo\nthree").unwrap();
        let orig = load_text_file(&root.0, &path).unwrap();
        save_text_file(&root.0, &orig, "changed\ntwo\nthree").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"changed\r\ntwo\nthree");
    }

    #[test]
    fn paths_outside_the_project_are_rejected() {
        let (root, outside) = (TestDirectory::new(), TestDirectory::new());
        let path = outside.0.join("text");
        fs::write(&path, b"outside").unwrap();
        assert_eq!(
            load_text_file(&root.0, &path),
            Err(FileError::OutsideProject)
        );
        assert!(matches!(
            list_directory(&root.0, &outside.0),
            Err(FileError::OutsideProject)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn failed_windows_replacement_keeps_original_and_cleans_reserved_backup() {
        let root = TestDirectory::new();
        let path = root.0.join("original.txt");
        fs::write(&path, b"original").unwrap();
        assert_eq!(
            replace_preserving_permissions(&root.0.join("missing-replacement"), &path, b"original"),
            Err(FileError::SaveFailed)
        );
        assert_eq!(
            (
                fs::read(&path).unwrap(),
                fs::read_dir(&root.0).unwrap().count()
            ),
            (b"original".to_vec(), 1)
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_retains_executable_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = TestDirectory::new();
        let path = root.0.join("script");
        fs::write(&path, b"first\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        let orig = load_text_file(&root.0, &path).unwrap();
        save_text_file(&root.0, &orig, "second\n").unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_directory_traversal_and_external_file_links_are_rejected() {
        use std::os::unix::fs::symlink;
        let (root, outside) = (TestDirectory::new(), TestDirectory::new());
        fs::write(outside.0.join("text"), b"outside").unwrap();
        symlink(&outside.0, root.0.join("folder-link")).unwrap();
        symlink(outside.0.join("text"), root.0.join("file-link")).unwrap();
        assert!(matches!(
            list_directory(&root.0, &root.0.join("folder-link")),
            Err(FileError::NotDirectory)
        ));
        assert_eq!(
            load_text_file(&root.0, &root.0.join("file-link")),
            Err(FileError::OutsideProject)
        );
        assert!(
            list_directory(&root.0, &root.0)
                .unwrap()
                .entries
                .iter()
                .all(|e| e.is_symlink && !e.is_dir)
        );
    }
}
