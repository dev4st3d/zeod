//! Workspace file discovery for `@` mentions, image/file attachments, and base64 encoding.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::protocol::PromptBlock;
use crate::services::clipboard::ClipboardImage;
use crate::services::paths::without_windows_verbatim_prefix;
use crate::services::project_files::{self, ImageKind, MAX_TEXT_BYTES};

const MAX_ATTACHMENT_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_SCAN_ENTRIES: usize = 16_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileCandidate {
    pub(crate) path: PathBuf,
    pub(crate) relative: String,
    pub(crate) filename: String,
    pub(crate) directory: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContextAttachment {
    File {
        path: PathBuf,
        relative: String,
        display_name: String,
    },
    Image {
        name: String,
        path: Option<PathBuf>,
        image: Arc<gpui::Image>,
        width: Option<u32>,
        height: Option<u32>,
    },
}

impl ContextAttachment {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::File { relative, .. } => relative.clone(),
            Self::Image {
                name,
                width,
                height,
                ..
            } => match (width, height) {
                (Some(w), Some(h)) => format!("{name} ({w}×{h})"),
                _ => name.clone(),
            },
        }
    }

    fn image(
        name: String,
        path: Option<PathBuf>,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<Self, String> {
        let format = gpui::ImageFormat::from_mime_type(mime)
            .ok_or_else(|| "Unsupported image format.".to_owned())?;
        let (width, height) = sniff_dimensions(&bytes);
        Ok(Self::Image {
            name,
            path,
            image: Arc::new(gpui::Image::from_bytes(format, bytes)),
            width,
            height,
        })
    }
}

pub(crate) fn load_file_attachment(
    workspace: &Path,
    path: &Path,
) -> Result<ContextAttachment, String> {
    if project_files::is_image_path(path) {
        return load_image_attachment(path);
    }
    let clean = without_windows_verbatim_prefix(path);
    let meta = fs::metadata(&clean).map_err(|_| "Could not read that file.".to_owned())?;
    if !meta.is_file() {
        return Err("Only regular files can be attached.".into());
    }
    if meta.len() as usize > MAX_TEXT_BYTES {
        return Err("That file is larger than 2 MiB.".into());
    }
    let relative = relative_display(workspace, &clean);
    let display_name = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative.clone());
    Ok(ContextAttachment::File {
        path: clean,
        relative,
        display_name,
    })
}

pub(crate) fn load_image_attachment(path: &Path) -> Result<ContextAttachment, String> {
    let clean = without_windows_verbatim_prefix(path);
    let meta = fs::metadata(&clean).map_err(|_| "Could not read that image.".to_owned())?;
    if !meta.is_file() {
        return Err("Selected path is not a file.".into());
    }
    if meta.len() as usize > MAX_ATTACHMENT_IMAGE_BYTES {
        return Err("Image attachments must be 20 MiB or smaller.".into());
    }
    let bytes = fs::read(&clean).map_err(|_| "Could not read image data.".to_owned())?;
    let mime_type = mime_for_image_path(&clean)
        .ok_or_else(|| "Unsupported image format. Use PNG, JPEG, GIF, WebP, or BMP.".to_owned())?;
    let name = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    ContextAttachment::image(name, Some(clean), mime_type, bytes)
}

pub(crate) fn image_from_clipboard(
    img: ClipboardImage,
    index: usize,
) -> Result<ContextAttachment, String> {
    if img.bytes.is_empty() {
        return Err("Clipboard image is empty.".into());
    }
    if img.bytes.len() > MAX_ATTACHMENT_IMAGE_BYTES {
        return Err("Clipboard image is larger than 20 MiB.".into());
    }
    ContextAttachment::image(
        format!("pasted-image-{index}.{}", img.extension),
        None,
        img.mime_type,
        img.bytes,
    )
}

pub(crate) fn build_prompt_blocks(
    workspace: &Path,
    raw_text: &str,
    attachments: &[ContextAttachment],
) -> Result<Vec<PromptBlock>, String> {
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    let mut text = raw_text.trim().to_owned();
    let mut extra_mentions = Vec::new();

    for att in attachments {
        match att {
            ContextAttachment::File { path, relative, .. } => {
                let mention = format!("@{relative}");
                if !text.contains(&mention) {
                    extra_mentions.push(mention);
                }
                if let Ok(bytes) = fs::read(path)
                    && bytes.len() <= MAX_TEXT_BYTES
                    && let Ok(content) = String::from_utf8(bytes)
                {
                    let uri = path_to_file_uri(path);
                    blocks.push(PromptBlock::Resource {
                        uri,
                        mime_type: "text/plain".into(),
                        text: content,
                    });
                }
            }
            ContextAttachment::Image { image, .. } => {
                blocks.push(PromptBlock::Image {
                    mime_type: image.format.mime_type().into(),
                    base64_data: encode_base64(&image.bytes),
                });
            }
        }
    }

    if !extra_mentions.is_empty() {
        let prefix = extra_mentions.join(" ");
        if text.is_empty() {
            text = prefix;
        } else {
            text = format!("{prefix}\n\n{text}");
        }
    }

    if !text.is_empty() {
        blocks.insert(0, PromptBlock::Text(text));
    } else if blocks.is_empty() {
        return Err("Enter a message or attach context before sending.".into());
    }

    let _ = workspace;
    Ok(blocks)
}

pub(crate) fn search_workspace_files(
    root: &Path,
    query: &str,
    limit: usize,
    cancel: &AtomicBool,
) -> Vec<FileCandidate> {
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return Vec::new();
    };
    let display_root = without_windows_verbatim_prefix(&canonical_root);
    let q = query.trim().to_ascii_lowercase().replace('\\', "/");
    let mut queue = VecDeque::from([(display_root.clone(), String::new())]);
    let mut scored: Vec<(u8, usize, FileCandidate)> = Vec::new();
    let mut visited = 0usize;

    while let Some((dir, prefix)) = queue.pop_front() {
        if cancel.load(Ordering::Acquire) || visited >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            if cancel.load(Ordering::Acquire) {
                return Vec::new();
            }
            visited += 1;
            if visited >= MAX_SCAN_ENTRIES {
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if ft.is_dir() {
                if !is_ignored_dir(&lower, &q) {
                    queue.push_back((without_windows_verbatim_prefix(&entry.path()), rel));
                }
                continue;
            }
            let rel_lower = rel.to_ascii_lowercase();
            let rank = if q.is_empty() {
                2
            } else if lower.starts_with(&q) {
                0
            } else if lower.contains(&q) {
                1
            } else if rel_lower.contains(&q) {
                2
            } else if fuzzy_subsequence(&rel_lower, &q) {
                3
            } else {
                continue;
            };
            scored.push((
                rank,
                rel.len(),
                FileCandidate {
                    path: without_windows_verbatim_prefix(&entry.path()),
                    relative: rel,
                    filename: name,
                    directory: prefix.clone(),
                },
            ));
        }
    }

    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.relative.cmp(&b.2.relative))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(_, _, c)| c).collect()
}

fn is_ignored_dir(lower: &str, query: &str) -> bool {
    const IGNORED: &[&str] = &[
        ".git",
        "target",
        "node_modules",
        ".next",
        "__pycache__",
        ".venv",
        "venv",
        "dist",
        "build",
    ];
    IGNORED.iter().any(|d| lower == *d && !query.contains(d))
}

fn fuzzy_subsequence(haystack: &str, needle: &str) -> bool {
    let mut chars = needle.chars();
    let Some(mut target) = chars.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == target {
            match chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

pub(crate) fn relative_display(workspace: &Path, path: &Path) -> String {
    let ws = without_windows_verbatim_prefix(workspace);
    let clean = without_windows_verbatim_prefix(path);
    if let Ok(rel) = clean.strip_prefix(&ws) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    clean.to_string_lossy().replace('\\', "/")
}

fn path_to_file_uri(path: &Path) -> String {
    let norm = without_windows_verbatim_prefix(path)
        .to_string_lossy()
        .replace('\\', "/");
    if norm.starts_with('/') {
        format!("file://{norm}")
    } else {
        format!("file:///{norm}")
    }
}

fn mime_for_image_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn sniff_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    // PNG IHDR: 8-byte signature + 4 len + 4 "IHDR" + 4 width + 4 height.
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (Some(w), Some(h));
    }
    // GIF header: "GIF87a" or "GIF89a" + u16 LE width + u16 LE height.
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (Some(w), Some(h));
    }
    // BMP header: "BM" + DIB header at offset 14; width at 18, height at 22.
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        if w > 0 && h > 0 {
            return (Some(w), Some(h));
        }
    }
    let _ = ImageKind::Png;
    (None, None)
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::test_support::TestDir;

    #[test]
    fn encodes_base64_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn searches_workspace_files_and_builds_multimodal_prompt() {
        let dir = TestDir::new("agy-context");
        fs::create_dir_all(dir.join("src/services")).unwrap();
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::write(dir.join("src/services/terminal_workspace.rs"), "fn hi() {}").unwrap();
        fs::write(dir.join("src/terminal.rs"), "fn term() {}").unwrap();
        fs::write(dir.join("target/debug/terminal.bin"), "ignored").unwrap();

        let cancel = AtomicBool::new(false);
        let hits = search_workspace_files(&dir.0, "term", 10, &cancel);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].filename, "terminal.rs");
        assert_eq!(hits[1].filename, "terminal_workspace.rs");
        assert_eq!(hits[1].directory, "src/services");

        let file_att = load_file_attachment(&dir.0, &dir.join("src/terminal.rs")).unwrap();
        let img_att = ContextAttachment::image(
            "shot.png".into(),
            None,
            "image/png",
            b"\x89PNG\r\n\x1a\n".to_vec(),
        )
        .unwrap();
        let blocks = build_prompt_blocks(&dir.0, "Check this", &[file_att, img_att]).unwrap();
        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], PromptBlock::Text(t) if t.contains("@src/terminal.rs")));
        assert!(matches!(&blocks[1], PromptBlock::Resource { text, .. } if text == "fn term() {}"));
        assert!(
            matches!(&blocks[2], PromptBlock::Image { mime_type, .. } if mime_type == "image/png")
        );
    }
}
