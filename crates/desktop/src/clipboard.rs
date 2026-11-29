use std::{
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, bail, ensure};
use gpui::{App, ClipboardEntry, ClipboardItem, ImageFormat};
use remoters_core::session::{
    ClipboardData, ClipboardImageFormat, MAX_CLIPBOARD_FILES_COUNT,
    MAX_CLIPBOARD_FILES_TOTAL_BYTES, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
    MAX_DROP_FILES_COUNT, MAX_FILE_TRANSFER_BYTES, default_file_staging_dir,
    sanitize_relative_path,
};

pub fn cleanup_stale_staging() {
    crate::platform::file_drop::cleanup_stale_staging_dirs(
        &default_file_staging_dir(),
        crate::platform::file_drop::STAGING_MAX_AGE,
    );
}

#[derive(Debug)]
pub enum LocalClipboard {
    Data(ClipboardData),
    Files {
        entries: Vec<(String, PathBuf)>,
        #[allow(dead_code)]
        total_bytes: u64,
    },
    /// OS clipboard currently holds file URLs, but they exceed auto-sync limits or contain
    /// no regular files. Recording the fingerprint prevents falling back to syncing the
    /// filename text or re-scanning large folders on every clipboard poll tick.
    SkippedFiles,
}

#[derive(Debug)]
pub enum ClipboardPoll {
    Empty,
    Unchanged,
    Changed { hash: u64, content: LocalClipboard },
}

pub fn clipboard_fingerprint(data: &ClipboardData) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    match data {
        ClipboardData::Text(text) => {
            feed(&[0]);
            feed(text.as_bytes());
        }
        ClipboardData::Image { format, bytes } => {
            feed(&[*format as u8]);
            feed(bytes);
        }
    }
    hash
}

/// Computes a deterministic FNV-1a fingerprint over copied filesystem paths plus their
/// sizes and modification times. Canonicalizes each path so OS symlink aliases (such as
/// macOS `/var` vs `/private/var`) always produce the exact same hash on write and read.
pub fn clipboard_files_fingerprint(paths: &[PathBuf]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    // Distinct domain tag so file selections never collide with Text (0) or Image (1..=7).
    feed(&[0xF1]);
    feed(&(paths.len() as u64).to_le_bytes());

    let mut normalized: Vec<PathBuf> = paths
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    normalized.sort();

    for path in &normalized {
        let lossy = path.to_string_lossy();
        feed(lossy.as_bytes());
        feed(&[0]);
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            let kind_tag: u8 = if meta.is_file() {
                1
            } else if meta.is_dir() {
                2
            } else {
                3
            };
            feed(&[kind_tag]);
            feed(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                feed(&dur.as_secs().to_le_bytes());
                feed(&dur.subsec_nanos().to_le_bytes());
            }
        }
    }
    hash
}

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

/// Writes local filesystem paths to the native OS file clipboard (`NSPasteboardTypeFileURL`
/// on macOS, `CF_HDROP` on Windows, `text/uri-list` on Linux) and returns the deterministic
/// fingerprint so callers can update `last_clipboard_hash` to prevent sync loops.
pub fn write_clipboard_files(paths: &[PathBuf]) -> Option<u64> {
    let existing: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
    if existing.is_empty() {
        return None;
    }
    if !write_system_clipboard_files(&existing) {
        return None;
    }
    Some(clipboard_files_fingerprint(&existing))
}

pub fn read_system_clipboard_files() -> Option<Vec<PathBuf>> {
    #[cfg(target_os = "macos")]
    {
        macos::read_files()
    }
    #[cfg(target_os = "windows")]
    {
        windows::read_files()
    }
    #[cfg(target_os = "linux")]
    {
        linux::read_system_clipboard_files()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

pub fn write_system_clipboard_files(paths: &[PathBuf]) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::write_files(paths)
    }
    #[cfg(target_os = "windows")]
    {
        windows::write_files(paths)
    }
    #[cfg(target_os = "linux")]
    {
        linux::write_system_clipboard_files(paths)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = paths;
        false
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn decode_nul_separated_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for chunk in bytes.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(chunk)
            && !s.is_empty()
        {
            paths.push(PathBuf::from(s));
        }
    }
    (!paths.is_empty()).then_some(paths)
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        ffi::{CString, c_char, c_void},
        path::PathBuf,
    };

    use super::decode_nul_separated_paths;

    unsafe extern "C" {
        fn remoters_macos_clipboard_free(ptr: *mut c_void);
        fn remoters_macos_clipboard_read_files(
            out_buf: *mut *mut c_char,
            out_len: *mut usize,
        ) -> bool;
        fn remoters_macos_clipboard_write_files(paths: *const *const c_char, count: usize) -> bool;
    }

    pub fn read_files() -> Option<Vec<PathBuf>> {
        let mut buf: *mut c_char = std::ptr::null_mut();
        let mut len: usize = 0;
        let ok = unsafe { remoters_macos_clipboard_read_files(&mut buf, &mut len) };
        if !ok || buf.is_null() || len == 0 {
            if !buf.is_null() {
                unsafe { remoters_macos_clipboard_free(buf.cast()) };
            }
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
        let parsed = decode_nul_separated_paths(slice);
        unsafe { remoters_macos_clipboard_free(buf.cast()) };
        parsed
    }

    pub fn write_files(paths: &[PathBuf]) -> bool {
        let c_paths: Vec<CString> = paths
            .iter()
            .filter_map(|p| p.to_str())
            .filter_map(|s| CString::new(s).ok())
            .collect();
        if c_paths.is_empty() {
            return false;
        }
        let ptrs: Vec<*const c_char> = c_paths.iter().map(|s| s.as_ptr()).collect();
        unsafe { remoters_macos_clipboard_write_files(ptrs.as_ptr(), ptrs.len()) }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::{
        ffi::{CString, c_char, c_void},
        path::PathBuf,
    };

    use super::decode_nul_separated_paths;

    unsafe extern "C" {
        fn remoters_windows_file_buffer_free(ptr: *mut c_void);
        fn remoters_windows_clipboard_read_files(
            out_buf: *mut *mut c_char,
            out_len: *mut usize,
        ) -> bool;
        fn remoters_windows_clipboard_write_files(
            paths: *const *const c_char,
            count: usize,
        ) -> bool;
    }

    pub fn read_files() -> Option<Vec<PathBuf>> {
        let mut buf: *mut c_char = std::ptr::null_mut();
        let mut len: usize = 0;
        let ok = unsafe { remoters_windows_clipboard_read_files(&mut buf, &mut len) };
        if !ok || buf.is_null() || len == 0 {
            if !buf.is_null() {
                unsafe { remoters_windows_file_buffer_free(buf.cast()) };
            }
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
        let parsed = decode_nul_separated_paths(slice);
        unsafe { remoters_windows_file_buffer_free(buf.cast()) };
        parsed
    }

    pub fn write_files(paths: &[PathBuf]) -> bool {
        let c_paths: Vec<CString> = paths
            .iter()
            .filter_map(|p| p.to_str())
            .filter_map(|s| CString::new(s).ok())
            .collect();
        if c_paths.is_empty() {
            return false;
        }
        let ptrs: Vec<*const c_char> = c_paths.iter().map(|s| s.as_ptr()).collect();
        unsafe { remoters_windows_clipboard_write_files(ptrs.as_ptr(), ptrs.len()) }
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClipboardTarget {
    FileUris,
    PngImage,
    Text,
}

#[cfg(any(target_os = "linux", test))]
fn clipboard_image_mime(format: ClipboardImageFormat) -> &'static str {
    match format {
        ClipboardImageFormat::Png => "image/png",
        ClipboardImageFormat::Jpeg => "image/jpeg",
        ClipboardImageFormat::Gif => "image/gif",
        ClipboardImageFormat::Webp => "image/webp",
        ClipboardImageFormat::Bmp => "image/bmp",
        ClipboardImageFormat::Svg => "image/svg+xml",
        ClipboardImageFormat::Tiff => "image/tiff",
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_clipboard_targets(targets: &str) -> Option<ClipboardTarget> {
    let mut has_png = false;
    let mut has_text = false;
    for line in targets.lines().map(str::trim) {
        if line.eq_ignore_ascii_case("text/uri-list") {
            return Some(ClipboardTarget::FileUris);
        }
        if line.eq_ignore_ascii_case("image/png") {
            has_png = true;
        }
        if matches!(
            line,
            "text/plain" | "text/plain;charset=utf-8" | "UTF8_STRING" | "STRING"
        ) {
            has_text = true;
        }
    }
    if has_png {
        Some(ClipboardTarget::PngImage)
    } else if has_text {
        Some(ClipboardTarget::Text)
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[cfg(any(target_os = "linux", test))]
fn percent_encode_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len() + 16);
    for &b in path.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let path_part = if let Some(rest) = trimmed.strip_prefix("file://localhost/") {
            format!("/{rest}")
        } else if let Some(rest) = trimmed.strip_prefix("file:///") {
            format!("/{rest}")
        } else {
            continue;
        };
        if let Some(decoded) = percent_decode_utf8(&path_part)
            && !decoded.is_empty()
            && !decoded.contains('\0')
        {
            paths.push(PathBuf::from(decoded));
        }
    }
    paths
}

#[cfg(any(target_os = "linux", test))]
fn encode_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let Some(raw) = path.to_str() else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let encoded = percent_encode_path(raw);
        if encoded.starts_with('/') {
            out.push_str("file://");
        } else {
            out.push_str("file:///");
        }
        out.push_str(&encoded);
        out.push_str("\r\n");
    }
    out
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct X11Env {
    display: String,
    xauthority: Option<PathBuf>,
}

#[cfg(any(target_os = "linux", test))]
fn discover_x11_env_from(
    env_display: Option<&str>,
    env_xauthority: Option<&str>,
    xdg_runtime_dir: Option<&Path>,
    home_dir: Option<&Path>,
    uid: Option<u32>,
    x11_socket_dir: Option<&Path>,
) -> X11Env {
    let display = env_display
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| discover_x11_display_from_sockets(x11_socket_dir))
        .unwrap_or_else(|| ":0".to_owned());

    let mut xauthority = env_xauthority
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);

    if xauthority.is_none() {
        let mut runtime_dirs: Vec<PathBuf> = Vec::new();
        if let Some(dir) = xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
            runtime_dirs.push(dir.to_path_buf());
        }
        if let Some(uid) = uid {
            let run_user = PathBuf::from(format!("/run/user/{uid}"));
            if !runtime_dirs.iter().any(|existing| existing == &run_user) {
                runtime_dirs.push(run_user);
            }
        }
        xauthority = runtime_dirs
            .iter()
            .find_map(|dir| find_mutter_xwayland_auth(dir));
    }

    if xauthority.is_none()
        && let Some(home) = home_dir
    {
        let candidate = home.join(".Xauthority");
        if candidate.is_file() {
            xauthority = Some(candidate);
        }
    }

    X11Env {
        display,
        xauthority,
    }
}

#[cfg(any(target_os = "linux", test))]
fn discover_x11_display_from_sockets(socket_dir: Option<&Path>) -> Option<String> {
    let dir = socket_dir?;
    let mut numbers: Vec<u32> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            text.strip_prefix('X')?.parse::<u32>().ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers.first().map(|n| format!(":{n}"))
}

#[cfg(any(target_os = "linux", test))]
fn find_mutter_xwayland_auth(dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            if !text.starts_with(".mutter-Xwaylandauth.") {
                return None;
            }
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().next().map(|(_, path)| path)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        io::Write,
        os::unix::fs::MetadataExt,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use remoters_core::session::{
        ClipboardData, ClipboardImageFormat, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
    };

    use super::{
        ClipboardTarget, X11Env, clipboard_image_mime, discover_x11_env_from, encode_uri_list,
        parse_clipboard_targets, parse_uri_list,
    };

    const WRITE_WAIT_TIMEOUT: Duration = Duration::from_millis(800);

    fn is_wayland() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }

    fn current_uid() -> Option<u32> {
        std::fs::metadata("/proc/self").ok().map(|meta| meta.uid())
    }

    fn discover_x11_env() -> X11Env {
        let env_display = std::env::var("DISPLAY").ok();
        let env_xauth = std::env::var("XAUTHORITY").ok();
        let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        discover_x11_env_from(
            env_display.as_deref(),
            env_xauth.as_deref(),
            xdg_runtime.as_deref(),
            home.as_deref(),
            current_uid(),
            Some(Path::new("/tmp/.X11-unix")),
        )
    }

    fn apply_x11_env(command: &mut Command, x11: Option<&X11Env>) {
        if let Some(x11) = x11 {
            command.env("DISPLAY", &x11.display);
            if let Some(xauthority) = &x11.xauthority {
                command.env("XAUTHORITY", xauthority);
            }
        }
    }

    fn run_read(
        program: &str,
        args: &[&str],
        limit: usize,
        x11: Option<&X11Env>,
    ) -> Option<Vec<u8>> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        apply_x11_env(&mut command, x11);
        let output = command.output().ok()?;
        if !output.status.success() || output.stdout.is_empty() || output.stdout.len() > limit {
            return None;
        }
        Some(output.stdout)
    }

    fn run_write(program: &str, args: &[&str], bytes: &[u8], x11: Option<&X11Env>) -> bool {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_x11_env(&mut command, x11);
        let Ok(mut child) = command.spawn() else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(bytes).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            drop(stdin);
        }
        let deadline = Instant::now() + WRITE_WAIT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    pub fn read_system_clipboard_files() -> Option<Vec<PathBuf>> {
        if is_wayland()
            && let Some(targets_bytes) = run_read(
                "wl-paste",
                &["--list-types"],
                MAX_CLIPBOARD_TEXT_BYTES,
                None,
            )
        {
            let targets = String::from_utf8_lossy(&targets_bytes);
            if parse_clipboard_targets(&targets) == Some(ClipboardTarget::FileUris)
                && let Some(uri_bytes) = run_read(
                    "wl-paste",
                    &["--type", "text/uri-list"],
                    MAX_CLIPBOARD_TEXT_BYTES,
                    None,
                )
            {
                let parsed = parse_uri_list(&String::from_utf8_lossy(&uri_bytes));
                if !parsed.is_empty() {
                    return Some(parsed);
                }
            }
        }
        let x11 = discover_x11_env();
        if let Some(targets_bytes) = run_read(
            "xclip",
            &["-o", "-selection", "clipboard", "-t", "TARGETS"],
            MAX_CLIPBOARD_TEXT_BYTES,
            Some(&x11),
        ) {
            let targets = String::from_utf8_lossy(&targets_bytes);
            if parse_clipboard_targets(&targets) == Some(ClipboardTarget::FileUris)
                && let Some(uri_bytes) = run_read(
                    "xclip",
                    &["-o", "-selection", "clipboard", "-t", "text/uri-list"],
                    MAX_CLIPBOARD_TEXT_BYTES,
                    Some(&x11),
                )
            {
                let parsed = parse_uri_list(&String::from_utf8_lossy(&uri_bytes));
                if !parsed.is_empty() {
                    return Some(parsed);
                }
            }
        }
        None
    }

    pub fn write_system_clipboard_files(paths: &[PathBuf]) -> bool {
        let encoded = encode_uri_list(paths);
        if encoded.is_empty() {
            return false;
        }
        let bytes = encoded.as_bytes();
        if is_wayland() && run_write("wl-copy", &["--type", "text/uri-list"], bytes, None) {
            return true;
        }
        let x11 = discover_x11_env();
        run_write(
            "xclip",
            &["-i", "-selection", "clipboard", "-t", "text/uri-list"],
            bytes,
            Some(&x11),
        )
    }

    pub fn read_system_clipboard() -> Option<ClipboardData> {
        if is_wayland() {
            if let Some(targets_bytes) = run_read(
                "wl-paste",
                &["--list-types"],
                MAX_CLIPBOARD_TEXT_BYTES,
                None,
            ) {
                let targets = String::from_utf8_lossy(&targets_bytes);
                match parse_clipboard_targets(&targets) {
                    Some(ClipboardTarget::FileUris) => return None,
                    Some(ClipboardTarget::PngImage) => {
                        if let Some(bytes) = run_read(
                            "wl-paste",
                            &["--type", "image/png"],
                            MAX_CLIPBOARD_IMAGE_BYTES,
                            None,
                        ) {
                            return Some(ClipboardData::Image {
                                format: ClipboardImageFormat::Png,
                                bytes,
                            });
                        }
                    }
                    Some(ClipboardTarget::Text) => {
                        if let Some(bytes) = run_read(
                            "wl-paste",
                            &["--no-newline", "--type", "text/plain;charset=utf-8"],
                            MAX_CLIPBOARD_TEXT_BYTES,
                            None,
                        )
                        .or_else(|| {
                            run_read(
                                "wl-paste",
                                &["--no-newline"],
                                MAX_CLIPBOARD_TEXT_BYTES,
                                None,
                            )
                        }) && let Ok(text) = String::from_utf8(bytes)
                            && !text.is_empty()
                        {
                            return Some(ClipboardData::Text(text));
                        }
                    }
                    None => {}
                }
            }
        }
        let x11 = discover_x11_env();
        if let Some(targets_bytes) = run_read(
            "xclip",
            &["-o", "-selection", "clipboard", "-t", "TARGETS"],
            MAX_CLIPBOARD_TEXT_BYTES,
            Some(&x11),
        ) {
            let targets = String::from_utf8_lossy(&targets_bytes);
            match parse_clipboard_targets(&targets) {
                Some(ClipboardTarget::FileUris) => return None,
                Some(ClipboardTarget::PngImage) => {
                    if let Some(bytes) = run_read(
                        "xclip",
                        &["-o", "-selection", "clipboard", "-t", "image/png"],
                        MAX_CLIPBOARD_IMAGE_BYTES,
                        Some(&x11),
                    ) {
                        return Some(ClipboardData::Image {
                            format: ClipboardImageFormat::Png,
                            bytes,
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(bytes) = run_read(
            "xclip",
            &["-o", "-selection", "clipboard"],
            MAX_CLIPBOARD_TEXT_BYTES,
            Some(&x11),
        )
        .or_else(|| run_read("xsel", &["-ob"], MAX_CLIPBOARD_TEXT_BYTES, Some(&x11)))
            && let Ok(text) = String::from_utf8(bytes)
            && !text.is_empty()
        {
            return Some(ClipboardData::Text(text));
        }
        None
    }

    pub fn write_system_clipboard(data: &ClipboardData) -> bool {
        let (mime, bytes): (&str, &[u8]) = match data {
            ClipboardData::Text(text) => ("text/plain;charset=utf-8", text.as_bytes()),
            ClipboardData::Image { format, bytes } => (clipboard_image_mime(*format), bytes),
        };
        if is_wayland() {
            let ok = match data {
                ClipboardData::Text(_) => run_write("wl-copy", &[], bytes, None),
                ClipboardData::Image { .. } => run_write("wl-copy", &["--type", mime], bytes, None),
            };
            if ok {
                return true;
            }
        }
        let x11 = discover_x11_env();
        let xclip_args: &[&str] = match data {
            ClipboardData::Text(_) => &["-i", "-selection", "clipboard", "-t", "UTF8_STRING"],
            ClipboardData::Image { .. } => &["-i", "-selection", "clipboard", "-t", mime],
        };
        if run_write("xclip", xclip_args, bytes, Some(&x11)) {
            return true;
        }
        if matches!(data, ClipboardData::Text(_)) && run_write("xsel", &["-ib"], bytes, Some(&x11))
        {
            return true;
        }
        false
    }
}

pub fn remote_receive_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let home = std::env::var_os("HOME").map(PathBuf::from);

    if let Some(home) = home {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        let desktop = home.join("Desktop");
        if desktop.is_dir() {
            return desktop;
        }
    }
    std::env::temp_dir().join("Remoters")
}

/// Collects regular files from a clipboard selection while strictly enforcing
/// `max_count` and `max_total_bytes` with early exit so copying huge folders or
/// multi-GB videos never blocks the UI thread or saturates the session.
pub fn collect_clipboard_file_entries(
    paths: &[PathBuf],
    max_count: usize,
    max_total_bytes: u64,
) -> Option<(Vec<(String, PathBuf)>, u64)> {
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        if meta.is_file() {
            let size = meta.len();
            total_bytes = total_bytes.checked_add(size)?;
            if total_bytes > max_total_bytes || entries.len() >= max_count {
                return None;
            }
            if sanitize_relative_path(&name).is_err() {
                continue;
            }
            entries.push((name, path.clone()));
        } else if meta.is_dir()
            && !collect_clipboard_dir(
                path,
                &name,
                max_count,
                max_total_bytes,
                &mut entries,
                &mut total_bytes,
            )
        {
            return None;
        }
    }
    (!entries.is_empty()).then_some((entries, total_bytes))
}

fn collect_clipboard_dir(
    dir: &Path,
    prefix: &str,
    max_count: usize,
    max_total_bytes: u64,
    entries: &mut Vec<(String, PathBuf)>,
    total_bytes: &mut u64,
) -> bool {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return true;
    };
    let mut children: Vec<_> = read_dir.flatten().collect();
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let child_path = child.path();
        let Ok(meta) = std::fs::symlink_metadata(&child_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let child_name = child.file_name().to_string_lossy().into_owned();
        let relative = format!("{prefix}/{child_name}");
        if meta.is_file() {
            let Some(next_total) = total_bytes.checked_add(meta.len()) else {
                return false;
            };
            if next_total > max_total_bytes || entries.len() >= max_count {
                return false;
            }
            if sanitize_relative_path(&relative).is_err() {
                continue;
            }
            *total_bytes = next_total;
            entries.push((relative, child_path));
        } else if meta.is_dir()
            && !collect_clipboard_dir(
                &child_path,
                &relative,
                max_count,
                max_total_bytes,
                entries,
                total_bytes,
            )
        {
            return false;
        }
    }
    true
}

pub fn collect_drop_entries(paths: &[PathBuf]) -> Result<Vec<(String, PathBuf)>> {
    let mut entries = Vec::new();
    for path in paths {
        let meta = std::fs::symlink_metadata(path)
            .with_context(|| format!("Cannot inspect dropped path {}.", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = path
            .file_name()
            .context("Dropped item has no file name.")?
            .to_string_lossy()
            .into_owned();
        if meta.is_file() {
            ensure!(
                meta.len() <= MAX_FILE_TRANSFER_BYTES,
                "{name} exceeds the 2 GiB transfer limit."
            );
            sanitize_relative_path(&name)?;
            entries.push((name, path.clone()));
        } else if meta.is_dir() {
            collect_dir(path, &name, &mut entries)?;
        }
        ensure!(
            entries.len() <= MAX_DROP_FILES_COUNT,
            "Drop at most {MAX_DROP_FILES_COUNT} files at once."
        );
    }
    if entries.is_empty() {
        bail!("No regular files were found in the dropped selection.");
    }
    Ok(entries)
}

fn collect_dir(dir: &Path, prefix: &str, entries: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut children = std::fs::read_dir(dir)
        .with_context(|| format!("Cannot read directory {}.", dir.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let child_path = child.path();
        let meta = std::fs::symlink_metadata(&child_path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let child_name = child.file_name().to_string_lossy().into_owned();
        let relative = format!("{prefix}/{child_name}");
        if meta.is_file() {
            ensure!(
                meta.len() <= MAX_FILE_TRANSFER_BYTES,
                "{relative} exceeds the 2 GiB transfer limit."
            );
            sanitize_relative_path(&relative)?;
            entries.push((relative, child_path));
            ensure!(
                entries.len() <= MAX_DROP_FILES_COUNT,
                "Drop at most {MAX_DROP_FILES_COUNT} files at once."
            );
        } else if meta.is_dir() {
            collect_dir(&child_path, &relative, entries)?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_fingerprint_distinguishes_text_and_image_formats() {
        let a = ClipboardData::Text("hello".into());
        let b = ClipboardData::Text("hello".into());
        let c = ClipboardData::Text("world".into());
        let img_png = ClipboardData::Image {
            format: ClipboardImageFormat::Png,
            bytes: vec![1, 2, 3],
        };
        let img_jpg = ClipboardData::Image {
            format: ClipboardImageFormat::Jpeg,
            bytes: vec![1, 2, 3],
        };
        assert_eq!(clipboard_fingerprint(&a), clipboard_fingerprint(&b));
        assert_ne!(clipboard_fingerprint(&a), clipboard_fingerprint(&c));
        assert_ne!(
            clipboard_fingerprint(&img_png),
            clipboard_fingerprint(&img_jpg)
        );
    }

    #[test]
    fn collect_drop_entries_handles_files_and_nested_directories() {
        let base = std::env::temp_dir().join(format!(
            "remoters-drop-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = base.join("bundle");
        let nested = folder.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let top_file = base.join("readme.md");
        let nested_file = nested.join("image.png");
        std::fs::write(&top_file, b"hi").unwrap();
        std::fs::write(&nested_file, b"png").unwrap();

        let entries = collect_drop_entries(&[top_file.clone(), folder]).unwrap();
        assert_eq!(
            entries,
            vec![
                ("readme.md".to_string(), top_file),
                ("bundle/sub/image.png".to_string(), nested_file),
            ]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_clipboard_targets_prioritizing_file_uris_before_image_and_text() {
        assert_eq!(
            parse_clipboard_targets("text/plain\nimage/png\ntext/uri-list\nUTF8_STRING\n"),
            Some(ClipboardTarget::FileUris)
        );
        assert_eq!(
            parse_clipboard_targets("text/plain\nimage/png\nUTF8_STRING\n"),
            Some(ClipboardTarget::PngImage)
        );
        assert_eq!(
            parse_clipboard_targets("TARGETS\nUTF8_STRING\n"),
            Some(ClipboardTarget::Text)
        );
        assert_eq!(parse_clipboard_targets("application/octet-stream"), None);
        assert_eq!(clipboard_image_mime(ClipboardImageFormat::Png), "image/png");
        assert_eq!(
            clipboard_image_mime(ClipboardImageFormat::Webp),
            "image/webp"
        );
    }

    #[test]
    fn parses_and_encodes_uri_list_with_spaces_and_unicode() {
        let paths = vec![
            PathBuf::from("/tmp/hello world.txt"),
            PathBuf::from("/tmp/文档/テスト.png"),
        ];
        let encoded = encode_uri_list(&paths);
        assert!(encoded.contains("file:///tmp/hello%20world.txt\r\n"));
        let raw_with_comments = format!(
            "# comment line\r\n{}\r\nfile://localhost/tmp/local%20file.bin\r\nhttps://example.com/skip\r\n",
            encoded
        );
        let decoded = parse_uri_list(&raw_with_comments);
        assert_eq!(
            decoded,
            vec![
                PathBuf::from("/tmp/hello world.txt"),
                PathBuf::from("/tmp/文档/テスト.png"),
                PathBuf::from("/tmp/local file.bin"),
            ]
        );
    }

    #[test]
    fn decodes_nul_separated_native_paths() {
        let raw = b"/tmp/a.txt\0/tmp/dir/b file.png\0";
        assert_eq!(
            decode_nul_separated_paths(raw),
            Some(vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/dir/b file.png"),
            ])
        );
        assert_eq!(decode_nul_separated_paths(b""), None);
        assert_eq!(decode_nul_separated_paths(b"\0\0"), None);
    }

    #[test]
    fn collect_clipboard_file_entries_enforces_size_and_count_limits() {
        let base = std::env::temp_dir().join(format!(
            "remoters-clip-limit-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let f1 = base.join("a.bin");
        let f2 = base.join("b.bin");
        std::fs::write(&f1, vec![1u8; 100]).unwrap();
        std::fs::write(&f2, vec![2u8; 100]).unwrap();

        let ok = collect_clipboard_file_entries(&[f1.clone(), f2.clone()], 2, 200).unwrap();
        assert_eq!(ok.0.len(), 2);
        assert_eq!(ok.1, 200);

        // Exceeds total byte limit -> returns None gracefully.
        assert!(collect_clipboard_file_entries(&[f1.clone(), f2.clone()], 10, 150).is_none());
        // Exceeds count limit -> returns None gracefully.
        assert!(collect_clipboard_file_entries(&[f1.clone(), f2.clone()], 1, 1024).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clipboard_files_fingerprint_is_order_independent_and_detects_size_change() {
        let base = std::env::temp_dir().join(format!(
            "remoters-clip-fp-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let f1 = base.join("one.txt");
        let f2 = base.join("two.txt");
        std::fs::write(&f1, b"hello").unwrap();
        std::fs::write(&f2, b"world").unwrap();

        let h1 = clipboard_files_fingerprint(&[f1.clone(), f2.clone()]);
        let h2 = clipboard_files_fingerprint(&[f2.clone(), f1.clone()]);
        assert_eq!(h1, h2);

        std::fs::write(&f1, b"hello updated").unwrap();
        let h3 = clipboard_files_fingerprint(&[f1.clone(), f2.clone()]);
        assert_ne!(h1, h3);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_native_file_clipboard_round_trip_matches_paths_and_fingerprint() {
        let base = std::env::temp_dir().join(format!(
            "remoters-macos-pb-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let f1 = base.join("sample file.txt");
        let f2 = base.join("中文.bin");
        std::fs::write(&f1, b"macos pasteboard test").unwrap();
        std::fs::write(&f2, b"123456").unwrap();

        let expected = vec![f1.clone(), f2.clone()];
        let written_hash = write_clipboard_files(&expected)
            .expect("writing file URLs to macOS NSPasteboard should succeed");
        let read_back = read_system_clipboard_files()
            .expect("reading file URLs back from macOS NSPasteboard should succeed");

        let mut expected_canon: Vec<PathBuf> = expected
            .iter()
            .map(|p| std::fs::canonicalize(p).unwrap())
            .collect();
        let mut read_canon: Vec<PathBuf> = read_back
            .iter()
            .map(|p| std::fs::canonicalize(p).unwrap())
            .collect();
        expected_canon.sort();
        read_canon.sort();
        assert_eq!(read_canon, expected_canon);

        // Critical for loop prevention: the hash computed on write MUST match the hash on read.
        let read_hash = clipboard_files_fingerprint(&read_back);
        assert_eq!(written_hash, read_hash);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn discovers_x11_display_fallback_and_mutter_xwaylandauth() {
        let base = std::env::temp_dir().join(format!(
            "remoters-x11-env-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let runtime_dir = base.join("runtime");
        let sockets_dir = base.join("sockets");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::create_dir_all(&sockets_dir).unwrap();
        let xauth_file = runtime_dir.join(".mutter-Xwaylandauth.XYZ123");
        std::fs::write(&xauth_file, b"auth").unwrap();
        std::fs::write(sockets_dir.join("X1"), b"").unwrap();

        // Discovers socket display and .mutter-Xwaylandauth.* when env vars are missing.
        let discovered = discover_x11_env_from(
            None,
            None,
            Some(&runtime_dir),
            Some(&base),
            None,
            Some(&sockets_dir),
        );
        assert_eq!(discovered.display, ":1");
        assert_eq!(discovered.xauthority.as_deref(), Some(xauth_file.as_path()));

        // Falls back to :0 when neither DISPLAY nor socket files exist.
        let fallback = discover_x11_env_from(
            Some(""),
            Some(""),
            Some(&runtime_dir),
            Some(&base),
            None,
            None,
        );
        assert_eq!(fallback.display, ":0");
        assert_eq!(fallback.xauthority.as_deref(), Some(xauth_file.as_path()));

        // Explicit env vars win over auto-discovery.
        let explicit = discover_x11_env_from(
            Some(":2"),
            Some("/tmp/custom-auth"),
            Some(&runtime_dir),
            Some(&base),
            None,
            Some(&sockets_dir),
        );
        assert_eq!(explicit.display, ":2");
        assert_eq!(explicit.xauthority, Some(PathBuf::from("/tmp/custom-auth")));

        let _ = std::fs::remove_dir_all(&base);
    }
}
