//! System clipboard reads for terminal paste.
//!
//! On Windows, GPUI reads copied files as one string with the paths run
//! together, and chooses between text and an image by format order. Paste asks
//! for each format explicitly instead.

use std::path::PathBuf;

/// What a terminal paste can type for the program. Anything else, such as an
/// image, stays on the clipboard for the program to read itself.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasteContent {
    Text(String),
    Files(Vec<PathBuf>),
}

/// Encoded raster image read from the system clipboard (PNG/JPEG/GIF/WebP/BMP).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClipboardImage {
    pub(crate) bytes: Vec<u8>,
    pub(crate) mime_type: &'static str,
    pub(crate) extension: &'static str,
}

#[cfg(all(windows, not(test)))]
pub(crate) fn paste_image(cx: &gpui::App) -> Option<ClipboardImage> {
    if let Some(img) = gpui_clipboard_image(cx) {
        return Some(img);
    }
    // GPUI picks just one format. Some apps advertise text before the actual PNG.
    if let Some(format) = clipboard_win::register_format("PNG")
        && clipboard_win::is_format_avail(format.get())
        && let Ok(bytes) = clipboard_win::get_clipboard::<Vec<u8>, _>(
            clipboard_win::formats::RawData(format.get()),
        )
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Some(ClipboardImage {
            bytes,
            mime_type: "image/png",
            extension: "png",
        });
    }
    // Preserve normal text paste from applications that also offer a bitmap.
    if clipboard_win::is_format_avail(clipboard_win::formats::CF_UNICODETEXT) {
        return None;
    }
    // Fall back to Windows CF_BITMAP / CF_DIB via clipboard-win as BMP bytes.
    if let Ok(bytes) = clipboard_win::get_clipboard(clipboard_win::formats::Bitmap)
        && !bytes.is_empty()
    {
        return Some(ClipboardImage {
            bytes,
            mime_type: "image/bmp",
            extension: "bmp",
        });
    }
    None
}

// GPUI's test platform has its own clipboard. Never read a user's real clipboard in tests.
#[cfg(any(not(windows), test))]
pub(crate) fn paste_image(cx: &gpui::App) -> Option<ClipboardImage> {
    gpui_clipboard_image(cx)
}

pub(crate) fn copied_image_files() -> Option<Vec<PathBuf>> {
    #[cfg(all(windows, not(test)))]
    if clipboard_win::is_format_avail(clipboard_win::formats::CF_HDROP)
        && let Ok(paths) = super::file_operations::system_clipboard_files()
        && !paths.is_empty()
        && paths
            .iter()
            .all(|path| super::project_files::is_image_path(path))
    {
        return Some(paths);
    }
    None
}

fn gpui_clipboard_image(cx: &gpui::App) -> Option<ClipboardImage> {
    let item = cx.read_from_clipboard()?;
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(image) = entry {
            let (mime_type, extension) = match image.format {
                gpui::ImageFormat::Png => ("image/png", "png"),
                gpui::ImageFormat::Jpeg => ("image/jpeg", "jpg"),
                gpui::ImageFormat::Gif => ("image/gif", "gif"),
                gpui::ImageFormat::Webp => ("image/webp", "webp"),
                gpui::ImageFormat::Bmp => ("image/bmp", "bmp"),
                gpui::ImageFormat::Tiff => ("image/tiff", "tiff"),
                _ => continue,
            };
            if !image.bytes.is_empty() {
                return Some(ClipboardImage {
                    bytes: image.bytes.clone(),
                    mime_type,
                    extension,
                });
            }
        }
    }
    None
}

#[cfg(windows)]
pub(crate) fn paste_content(_: &gpui::App) -> Option<PasteContent> {
    use clipboard_win::formats::{CF_HDROP, CF_UNICODETEXT};
    // Text wins over files and images: apps such as Excel offer several formats.
    if clipboard_win::is_format_avail(CF_UNICODETEXT)
        && let Ok(text) = clipboard_win::get_clipboard_string()
        && !text.is_empty()
    {
        return Some(PasteContent::Text(text));
    }
    if clipboard_win::is_format_avail(CF_HDROP)
        && let Ok(paths) = super::file_operations::system_clipboard_files()
        && !paths.is_empty()
    {
        return Some(PasteContent::Files(paths));
    }
    None
}

#[cfg(not(windows))]
pub(crate) fn paste_content(cx: &gpui::App) -> Option<PasteContent> {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .filter(|text| !text.is_empty())
        .map(PasteContent::Text)
}
