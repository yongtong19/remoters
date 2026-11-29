use gpui::{App, ClipboardEntry, ClipboardItem, ImageFormat};
use remoters_core::session::{
    ClipboardData, ClipboardImageFormat, MAX_CLIPBOARD_FILES_COUNT,
    MAX_CLIPBOARD_FILES_TOTAL_BYTES, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
};

pub use remoters_desktop_engine::clipboard::*;

/// Returns the fingerprint of the current local clipboard without walking directory trees.
pub fn read_local_clipboard_hash(cx: &App) -> Option<u64> {
    if let Some(paths) = read_system_clipboard_files() {
        return Some(clipboard_files_fingerprint(&paths));
    }
    read_clipboard(cx).map(|(hash, _)| hash)
}

/// Polls the local OS clipboard, prioritizing native file selections BEFORE text/images
/// (Finder and Explorer place both file URLs and filename text on the clipboard).
///
/// Short-circuits immediately when the top-level file fingerprint matches `last_hash` so
/// periodic UI-thread polling never re-walks copied folders when nothing changed.
pub fn read_local_clipboard_if_changed(cx: &App, last_hash: Option<u64>) -> ClipboardPoll {
    if let Some(paths) = read_system_clipboard_files() {
        let hash = clipboard_files_fingerprint(&paths);
        if last_hash == Some(hash) {
            return ClipboardPoll::Unchanged;
        }
        let content = match collect_clipboard_file_entries(
            &paths,
            MAX_CLIPBOARD_FILES_COUNT,
            MAX_CLIPBOARD_FILES_TOTAL_BYTES,
        ) {
            Some((entries, total_bytes)) if !entries.is_empty() => LocalClipboard::Files {
                entries,
                total_bytes,
            },
            _ => LocalClipboard::SkippedFiles,
        };
        return ClipboardPoll::Changed { hash, content };
    }
    match read_clipboard(cx) {
        Some((hash, _)) if last_hash == Some(hash) => ClipboardPoll::Unchanged,
        Some((hash, data)) => ClipboardPoll::Changed {
            hash,
            content: LocalClipboard::Data(data),
        },
        None => ClipboardPoll::Empty,
    }
}

pub fn read_clipboard(cx: &App) -> Option<(u64, ClipboardData)> {
    #[cfg(target_os = "linux")]
    if let Some(data) = linux::read_system_clipboard() {
        return Some((clipboard_fingerprint(&data), data));
    }
    read_gpui_clipboard(cx)
}

fn read_gpui_clipboard(cx: &App) -> Option<(u64, ClipboardData)> {
    let item = cx.read_from_clipboard()?;
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(text) => {
                let value = text.text();
                if !value.is_empty() && value.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                    let data = ClipboardData::Text(value.to_owned());
                    return Some((clipboard_fingerprint(&data), data));
                }
            }
            ClipboardEntry::Image(image) => {
                if !image.bytes.is_empty() && image.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES {
                    let data = ClipboardData::Image {
                        format: from_gpui_image_format(image.format),
                        bytes: image.bytes.clone(),
                    };
                    return Some((clipboard_fingerprint(&data), data));
                }
            }
        }
    }
    None
}

pub fn write_clipboard(cx: &mut App, data: ClipboardData) -> u64 {
    let hash = clipboard_fingerprint(&data);
    #[cfg(target_os = "linux")]
    if linux::write_system_clipboard(&data) {
        return hash;
    }
    let item = match data {
        ClipboardData::Text(text) => ClipboardItem::new_string(text),
        ClipboardData::Image { format, bytes } => {
            let image = gpui::Image::from_bytes(to_gpui_image_format(format), bytes);
            ClipboardItem::new_image(&image)
        }
    };
    cx.write_to_clipboard(item);
    hash
}


fn from_gpui_image_format(format: ImageFormat) -> ClipboardImageFormat {
    match format {
        ImageFormat::Png => ClipboardImageFormat::Png,
        ImageFormat::Jpeg => ClipboardImageFormat::Jpeg,
        ImageFormat::Gif => ClipboardImageFormat::Gif,
        ImageFormat::Webp => ClipboardImageFormat::Webp,
        ImageFormat::Bmp => ClipboardImageFormat::Bmp,
        ImageFormat::Svg => ClipboardImageFormat::Svg,
        ImageFormat::Tiff => ClipboardImageFormat::Tiff,
    }
}

fn to_gpui_image_format(format: ClipboardImageFormat) -> ImageFormat {
    match format {
        ClipboardImageFormat::Png => ImageFormat::Png,
        ClipboardImageFormat::Jpeg => ImageFormat::Jpeg,
        ClipboardImageFormat::Gif => ImageFormat::Gif,
        ClipboardImageFormat::Webp => ImageFormat::Webp,
        ClipboardImageFormat::Bmp => ImageFormat::Bmp,
        ClipboardImageFormat::Svg => ImageFormat::Svg,
        ClipboardImageFormat::Tiff => ImageFormat::Tiff,
    }
}

