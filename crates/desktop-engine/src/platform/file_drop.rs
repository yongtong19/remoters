use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use remoters_core::session::unique_destination;

pub const STAGING_MAX_AGE: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DropDeliveryOutcome {
    DeliveredToDesktop {
        count: usize,
        directory: PathBuf,
    },
    DeliveredToFolder {
        count: usize,
        directory: PathBuf,
    },
    #[allow(dead_code)]
    DeliveredToWindow {
        count: usize,
    },
    SavedToDownloads {
        count: usize,
        directory: PathBuf,
    },
}

pub fn map_normalized_to_screen(nx: f32, ny: f32, bounds: (i32, i32, u32, u32)) -> (i32, i32) {
    let (origin_x, origin_y, width, height) = bounds;
    let cx = if nx.is_finite() {
        nx.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let cy = if ny.is_finite() {
        ny.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let dx = (f64::from(cx) * f64::from(width.saturating_sub(1))).round() as i32;
    let dy = (f64::from(cy) * f64::from(height.saturating_sub(1))).round() as i32;
    (origin_x.saturating_add(dx), origin_y.saturating_add(dy))
}

/// Removes stale `<staging_root>/drop/*` and `<staging_root>/clipboard/*` batch directories
/// older than `max_age` so temp storage never grows unbounded.
pub fn cleanup_stale_staging_dirs(staging_root: &Path, max_age: Duration) {
    let now = SystemTime::now();
    for bucket in ["drop", "clipboard"] {
        let dir = staging_root.join(bucket);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = now.duration_since(modified) else {
                continue;
            };
            if age >= max_age {
                if meta.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}

pub fn move_items_into_directory(
    top_level_items: &[PathBuf],
    batch_staging_dir: Option<&Path>,
    destination_dir: &Path,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(destination_dir).with_context(|| {
        format!(
            "Failed to create drop destination directory {}.",
            destination_dir.display()
        )
    })?;
    let mut moved = Vec::with_capacity(top_level_items.len());
    for src in top_level_items {
        let Some(file_name) = src.file_name() else {
            continue;
        };
        if !src.exists() {
            continue;
        }
        let dst = unique_destination(destination_dir, Path::new(file_name))?;
        move_path_with_fallback(src, &dst)?;
        moved.push(dst);
    }
    if let Some(batch_dir) = batch_staging_dir {
        // Only removes the staging batch directory when empty.
        let _ = std::fs::remove_dir(batch_dir);
    }
    Ok(moved)
}

fn move_path_with_fallback(src: &Path, dst: &Path) -> Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-device move fallback (e.g. /tmp -> ~/Desktop or mounted volume).
    copy_path_recursive(src, dst)?;
    let meta = std::fs::symlink_metadata(src)?;
    if meta.is_dir() {
        std::fs::remove_dir_all(src)?;
    } else {
        std::fs::remove_file(src)?;
    }
    Ok(())
}

fn copy_path_recursive(src: &Path, dst: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(src)
        .with_context(|| format!("Cannot inspect staged item {}.", src.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst).with_context(|| {
            format!(
                "Failed to copy staged file {} to {}.",
                src.display(),
                dst.display()
            )
        })?;
    } else if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_path_recursive(&child_src, &child_dst)?;
        }
    }
    Ok(())
}

pub fn deliver_drop_batch(
    top_level_items: &[PathBuf],
    batch_staging_dir: &Path,
    drop_point: Option<(f32, f32)>,
    monitor_bounds: Option<(i32, i32, u32, u32)>,
) -> Result<DropDeliveryOutcome> {
    let count = top_level_items.len();
    if count == 0 {
        let downloads = crate::clipboard::remote_receive_dir();
        return Ok(DropDeliveryOutcome::SavedToDownloads {
            count: 0,
            directory: downloads,
        });
    }

    if let (Some((nx, ny)), Some(bounds)) = (drop_point, monitor_bounds) {
        let (screen_x, screen_y) = map_normalized_to_screen(nx, ny, bounds);

        #[cfg(target_os = "macos")]
        if let Some(outcome) =
            macos::deliver_at_point(screen_x, screen_y, top_level_items, batch_staging_dir)
        {
            return Ok(outcome);
        }

        #[cfg(target_os = "windows")]
        if let Some(outcome) =
            windows::deliver_at_point(screen_x, screen_y, top_level_items, batch_staging_dir)
        {
            return Ok(outcome);
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = (screen_x, screen_y);
    }

    let downloads = crate::clipboard::remote_receive_dir();
    let moved = move_items_into_directory(top_level_items, Some(batch_staging_dir), &downloads)?;
    Ok(DropDeliveryOutcome::SavedToDownloads {
        count: moved.len().max(count),
        directory: downloads,
    })
}

#[cfg(any(target_os = "macos", test))]
fn match_finder_window_folder(
    script_output: &str,
    target_bounds: (i32, i32, i32, i32),
    target_name: &str,
) -> Option<PathBuf> {
    let (tx, ty, tw, th) = target_bounds;
    let tr = tx.saturating_add(tw);
    let tb = ty.saturating_add(th);

    let mut best: Option<(i64, bool, PathBuf)> = None;
    for line in script_output.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(bounds_raw) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(path_raw) = parts.next() else {
            continue;
        };
        let path_trimmed = path_raw.trim();
        if path_trimmed.is_empty() {
            continue;
        }
        let coords: Vec<i32> = bounds_raw
            .split(',')
            .filter_map(|s| s.trim().parse::<i32>().ok())
            .collect();
        if coords.len() != 4 {
            continue;
        }
        let dist = i64::from((coords[0] - tx).abs())
            + i64::from((coords[1] - ty).abs())
            + i64::from((coords[2] - tr).abs())
            + i64::from((coords[3] - tb).abs());
        let name_matches = !target_name.is_empty() && name.trim() == target_name.trim();
        let candidate = PathBuf::from(path_trimmed);
        match &best {
            None => best = Some((dist, name_matches, candidate)),
            Some((best_dist, best_name, _)) => {
                if dist < *best_dist || (dist == *best_dist && name_matches && !*best_name) {
                    best = Some((dist, name_matches, candidate));
                }
            }
        }
    }
    best.and_then(|(dist, name_matches, path)| {
        // Allow reasonable chrome/titlebar delta between CGWindow bounds and Finder AppleScript bounds.
        if dist <= 160 || name_matches {
            Some(path)
        } else {
            None
        }
    })
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        ffi::CStr,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    use super::{DropDeliveryOutcome, match_finder_window_folder, move_items_into_directory};

    const REMOTERS_MACOS_DROP_DESKTOP: u8 = 1;
    const REMOTERS_MACOS_DROP_FINDER_WINDOW: u8 = 2;
    const OSASCRIPT_TIMEOUT: Duration = Duration::from_millis(900);

    #[repr(C)]
    pub(super) struct RemotersMacosDropTarget {
        pub(super) kind: u8,
        bounds_x: i32,
        bounds_y: i32,
        bounds_w: i32,
        bounds_h: i32,
        pid: i32,
        window_name: [std::ffi::c_char; 512],
        bundle_id: [std::ffi::c_char; 256],
        owner_name: [std::ffi::c_char; 256],
        desktop_dir: [std::ffi::c_char; 1024],
        finder_folder: [std::ffi::c_char; 1024],
    }

    unsafe extern "C" {
        pub(super) fn remoters_macos_inspect_drop_target(
            x: f64,
            y: f64,
            out_target: *mut RemotersMacosDropTarget,
        ) -> bool;
    }

    fn c_buf_to_string(buf: &[std::ffi::c_char]) -> String {
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    fn query_finder_window_folder(
        bounds: (i32, i32, i32, i32),
        window_name: &str,
    ) -> Option<PathBuf> {
        const SCRIPT: &str = r#"
tell application "Finder"
    set out to ""
    repeat with w in every Finder window
        try
            set b to bounds of w
            set n to name of w
            set p to POSIX path of (target of w as alias)
            set out to out & (item 1 of b) & "," & (item 2 of b) & "," & (item 3 of b) & "," & (item 4 of b) & tab & n & tab & p & linefeed
        end try
    end repeat
    return out
end tell
"#;
        let mut child = Command::new("/usr/bin/osascript")
            .args(["-e", SCRIPT])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + OSASCRIPT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let output = child.wait_with_output().ok()?;
                    let text = String::from_utf8_lossy(&output.stdout);
                    let folder = match_finder_window_folder(&text, bounds, window_name)?;
                    return folder.is_dir().then_some(folder);
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    pub fn deliver_at_point(
        screen_x: i32,
        screen_y: i32,
        top_level_items: &[PathBuf],
        batch_staging_dir: &Path,
    ) -> Option<DropDeliveryOutcome> {
        let mut target = std::mem::MaybeUninit::<RemotersMacosDropTarget>::zeroed();
        let ok = unsafe {
            remoters_macos_inspect_drop_target(
                f64::from(screen_x),
                f64::from(screen_y),
                target.as_mut_ptr(),
            )
        };
        if !ok {
            return None;
        }
        let target = unsafe { target.assume_init() };
        match target.kind {
            REMOTERS_MACOS_DROP_DESKTOP => {
                let desktop_str = c_buf_to_string(&target.desktop_dir);
                let desktop_dir = if !desktop_str.is_empty() {
                    PathBuf::from(desktop_str)
                } else {
                    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Desktop"))?
                };
                let moved = move_items_into_directory(
                    top_level_items,
                    Some(batch_staging_dir),
                    &desktop_dir,
                )
                .ok()?;
                Some(DropDeliveryOutcome::DeliveredToDesktop {
                    count: moved.len().max(top_level_items.len()),
                    directory: desktop_dir,
                })
            }
            REMOTERS_MACOS_DROP_FINDER_WINDOW => {
                let ax_folder = c_buf_to_string(&target.finder_folder);
                let folder = if !ax_folder.is_empty() && Path::new(&ax_folder).is_dir() {
                    PathBuf::from(ax_folder)
                } else {
                    let name = c_buf_to_string(&target.window_name);
                    let bounds = (
                        target.bounds_x,
                        target.bounds_y,
                        target.bounds_w,
                        target.bounds_h,
                    );
                    query_finder_window_folder(bounds, &name)?
                };
                let moved =
                    move_items_into_directory(top_level_items, Some(batch_staging_dir), &folder)
                        .ok()?;
                Some(DropDeliveryOutcome::DeliveredToFolder {
                    count: moved.len().max(top_level_items.len()),
                    directory: folder,
                })
            }
            _ => None,
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::{
        ffi::{CString, c_char, c_void},
        path::{Path, PathBuf},
    };

    use super::{DropDeliveryOutcome, move_items_into_directory};

    const WIN_DROP_DESKTOP: u8 = 1;
    const WIN_DROP_EXPLORER: u8 = 2;
    const WIN_DROP_OLE_ACCEPTED: u8 = 3;

    unsafe extern "C" {
        fn remoters_windows_file_buffer_free(ptr: *mut c_void);
        fn remoters_windows_deliver_drop(
            screen_x: i32,
            screen_y: i32,
            paths: *const *const c_char,
            count: usize,
            out_folder_buf: *mut *mut c_char,
            out_folder_len: *mut usize,
        ) -> u8;
    }

    pub fn deliver_at_point(
        screen_x: i32,
        screen_y: i32,
        top_level_items: &[PathBuf],
        batch_staging_dir: &Path,
    ) -> Option<DropDeliveryOutcome> {
        let c_paths: Vec<CString> = top_level_items
            .iter()
            .filter_map(|p| p.to_str())
            .filter_map(|s| CString::new(s).ok())
            .collect();
        if c_paths.is_empty() {
            return None;
        }
        let ptrs: Vec<*const c_char> = c_paths.iter().map(|s| s.as_ptr()).collect();
        let mut folder_buf: *mut c_char = std::ptr::null_mut();
        let mut folder_len: usize = 0;

        let status = unsafe {
            remoters_windows_deliver_drop(
                screen_x,
                screen_y,
                ptrs.as_ptr(),
                ptrs.len(),
                &mut folder_buf,
                &mut folder_len,
            )
        };

        let folder = if !folder_buf.is_null() && folder_len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(folder_buf.cast::<u8>(), folder_len) };
            let path = std::str::from_utf8(slice).ok().map(PathBuf::from);
            unsafe { remoters_windows_file_buffer_free(folder_buf.cast()) };
            path
        } else {
            if !folder_buf.is_null() {
                unsafe { remoters_windows_file_buffer_free(folder_buf.cast()) };
            }
            None
        };

        match status {
            WIN_DROP_DESKTOP => {
                let desktop = folder?;
                let moved =
                    move_items_into_directory(top_level_items, Some(batch_staging_dir), &desktop)
                        .ok()?;
                Some(DropDeliveryOutcome::DeliveredToDesktop {
                    count: moved.len().max(top_level_items.len()),
                    directory: desktop,
                })
            }
            WIN_DROP_EXPLORER => {
                let dir = folder?;
                let moved =
                    move_items_into_directory(top_level_items, Some(batch_staging_dir), &dir)
                        .ok()?;
                Some(DropDeliveryOutcome::DeliveredToFolder {
                    count: moved.len().max(top_level_items.len()),
                    directory: dir,
                })
            }
            WIN_DROP_OLE_ACCEPTED => Some(DropDeliveryOutcome::DeliveredToWindow {
                count: top_level_items.len(),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_normalized_drop_points_to_monitor_screen_coordinates() {
        assert_eq!(
            map_normalized_to_screen(0.0, 0.0, (0, 0, 1920, 1080)),
            (0, 0)
        );
        assert_eq!(
            map_normalized_to_screen(1.0, 1.0, (0, 0, 1920, 1080)),
            (1919, 1079)
        );
        // Secondary monitor with negative/offset origin.
        assert_eq!(
            map_normalized_to_screen(0.5, 0.5, (-1920, 100, 1920, 1080)),
            (-960, 640)
        );
        // Clamps out-of-range and NaN values safely.
        assert_eq!(
            map_normalized_to_screen(-0.5, 1.5, (10, 20, 100, 200)),
            (10, 219)
        );
        assert_eq!(
            map_normalized_to_screen(f32::NAN, f32::INFINITY, (0, 0, 101, 201)),
            (50, 100)
        );
    }

    #[test]
    fn matches_macos_finder_window_folder_by_bounds_and_name() {
        let output = "100,120,900,720\tDocuments\t/Users/alice/Documents/\n\
                      200,200,1000,800\tProjects\t/Users/alice/Projects/\n";
        assert_eq!(
            match_finder_window_folder(output, (100, 120, 800, 600), "Documents"),
            Some(PathBuf::from("/Users/alice/Documents/"))
        );
        assert_eq!(
            match_finder_window_folder(output, (205, 198, 800, 600), "Projects"),
            Some(PathBuf::from("/Users/alice/Projects/"))
        );
        // Unrelated bounds & name returns None.
        assert_eq!(
            match_finder_window_folder(output, (1500, 1500, 400, 300), "Other"),
            None
        );
    }

    #[test]
    fn moves_staged_files_and_folders_with_deduplication_and_cleans_batch_dir() {
        let base = std::env::temp_dir().join(format!(
            "remoters-file-drop-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let batch = base.join("drop/42");
        let dst = base.join("desktop");
        std::fs::create_dir_all(batch.join("folder/nested")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();

        let existing = dst.join("note.txt");
        std::fs::write(&existing, b"original").unwrap();

        let staged_file = batch.join("note.txt");
        let staged_folder = batch.join("folder");
        std::fs::write(&staged_file, b"incoming").unwrap();
        std::fs::write(staged_folder.join("nested/data.bin"), b"1234").unwrap();

        let moved =
            move_items_into_directory(&[staged_file, staged_folder], Some(&batch), &dst).unwrap();
        assert_eq!(moved.len(), 2);
        assert_eq!(std::fs::read(&existing).unwrap(), b"original");
        assert_eq!(
            std::fs::read(dst.join("note (1).txt")).unwrap(),
            b"incoming"
        );
        assert_eq!(
            std::fs::read(dst.join("folder/nested/data.bin")).unwrap(),
            b"1234"
        );
        assert!(!batch.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cleans_up_stale_staging_subdirectories_without_touching_fresh_ones() {
        let base = std::env::temp_dir().join(format!(
            "remoters-staging-clean-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let drop_batch = base.join("drop/1");
        let clip_batch = base.join("clipboard/2");
        std::fs::create_dir_all(&drop_batch).unwrap();
        std::fs::create_dir_all(&clip_batch).unwrap();
        std::fs::write(drop_batch.join("a.txt"), b"a").unwrap();
        std::fs::write(clip_batch.join("b.txt"), b"b").unwrap();

        // With 1 hour threshold, fresh dirs survive.
        cleanup_stale_staging_dirs(&base, Duration::from_secs(3600));
        assert!(drop_batch.exists());
        assert!(clip_batch.exists());

        // With zero threshold, stale dirs are removed.
        cleanup_stale_staging_dirs(&base, Duration::ZERO);
        assert!(!drop_batch.exists());
        assert!(!clip_batch.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_inspect_drop_target_executes_cleanly() {
        let mut target = std::mem::MaybeUninit::<macos::RemotersMacosDropTarget>::zeroed();
        let ok =
            unsafe { macos::remoters_macos_inspect_drop_target(100.0, 100.0, target.as_mut_ptr()) };
        assert!(ok);
        let target = unsafe { target.assume_init() };
        assert!(
            matches!(target.kind, 1..=3),
            "expected desktop/finder/other-app kind, got {}",
            target.kind
        );
    }
}
