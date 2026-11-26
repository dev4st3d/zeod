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
