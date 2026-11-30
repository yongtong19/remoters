//! Native host window enumeration, window control, and whitelisted app launcher
//! for Coherence Mode across Windows, macOS, and Linux.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use remoters_core::{
    CoherenceAppEntry, CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Snapshot of visible host windows relative to the active captured monitor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CoherencePlatformSnapshot {
    pub screen_width: u32,
    pub screen_height: u32,
    pub atlas_width: Option<u32>,
    pub atlas_height: Option<u32>,
    pub windows: Vec<CoherenceWindowDescriptor>,
}

/// Platform-specific host window manager & safe app launcher backend.
pub trait CoherenceBackend: Send + Sync {
    fn snapshot_windows(
        &self,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<CoherencePlatformSnapshot>;

    fn focus_window(&self, window_id: u64) -> Result<()>;

    fn move_resize_window(
        &self,
        window_id: u64,
        bounds: CoherenceWindowRect,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<()>;

    fn set_window_state(&self, window_id: u64, state: CoherenceWindowState) -> Result<()>;

    fn close_window(&self, window_id: u64) -> Result<()>;

    fn list_apps(&self) -> Result<Vec<CoherenceAppEntry>>;

    fn launch_app(&self, app_id: &str, allowed_apps: &[CoherenceAppEntry]) -> Result<()>;
}

/// Constructs the native [`CoherenceBackend`] for the current host OS.
pub fn native_backend() -> Arc<dyn CoherenceBackend> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsCoherenceBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacosCoherenceBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxCoherenceBackend::new())
    }
}

/// Converts virtual-desktop coordinates `(x, y, width, height)` to coordinates relative
/// to the active captured monitor `(mon_x, mon_y, mon_w, mon_h)`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn normalize_window_rect_to_monitor(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitor_bounds: Option<(i32, i32, u32, u32)>,
) -> CoherenceWindowRect {
    let (mon_x, mon_y) = monitor_bounds.map_or((0, 0), |(mx, my, _, _)| (mx, my));
    CoherenceWindowRect {
        x: x.saturating_sub(mon_x),
        y: y.saturating_sub(mon_y),
        width,
        height,
    }
}

/// Converts active-monitor-relative window coordinates back into OS virtual-desktop coordinates.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn monitor_relative_to_virtual_rect(
    rect: CoherenceWindowRect,
    monitor_bounds: Option<(i32, i32, u32, u32)>,
) -> (i32, i32, i32, i32) {
    let (mon_x, mon_y) = monitor_bounds.map_or((0, 0), |(mx, my, _, _)| (mx, my));
    let vx = rect.x.saturating_add(mon_x);
    let vy = rect.y.saturating_add(mon_y);
    let vw = rect.width.min(i32::MAX as u32) as i32;
    let vh = rect.height.min(i32::MAX as u32) as i32;
    (vx, vy, vw, vh)
}

/// Normalizes a physical monitor screen size `(w, h)` into host logical points using `dpi_scale`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn scale_screen_div(width: u32, height: u32, dpi_scale: f32) -> (u32, u32) {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.5 {
        dpi_scale
    } else {
        1.0
    };
    (
        ((width as f32 / scale).round() as i32).max(1) as u32,
        ((height as f32 / scale).round() as i32).max(1) as u32,
    )
}

/// Normalizes a physical monitor-relative [`CoherenceWindowRect`] into host logical points
/// by dividing coordinates and dimensions by `dpi_scale`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn scale_rect_div(rect: CoherenceWindowRect, dpi_scale: f32) -> CoherenceWindowRect {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.5 {
        dpi_scale
    } else {
        1.0
    };
    CoherenceWindowRect {
        x: (rect.x as f32 / scale).round() as i32,
        y: (rect.y as f32 / scale).round() as i32,
        width: ((rect.width as f32 / scale).round() as i32).max(1) as u32,
        height: ((rect.height as f32 / scale).round() as i32).max(1) as u32,
    }
}

/// Converts a logical [`CoherenceWindowRect`] back into physical monitor-relative pixels
/// by multiplying coordinates and dimensions by `dpi_scale`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn scale_rect_mul(rect: CoherenceWindowRect, dpi_scale: f32) -> CoherenceWindowRect {
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.5 {
        dpi_scale
    } else {
        1.0
    };
    CoherenceWindowRect {
        x: (rect.x as f32 * scale).round() as i32,
        y: (rect.y as f32 * scale).round() as i32,
        width: ((rect.width as f32 * scale).round() as i32).max(1) as u32,
        height: ((rect.height as f32 * scale).round() as i32).max(1) as u32,
    }
}

/// Looks up `app_id` strictly inside the host-enumerated whitelist returned by `list_apps()`.
/// Returns `None` for any unknown, empty, or NUL-containing identifier.
pub(crate) fn resolve_whitelisted_app<'a>(
    app_id: &str,
    allowed_apps: &'a [CoherenceAppEntry],
) -> Option<&'a CoherenceAppEntry> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    allowed_apps.iter().find(|entry| entry.id == trimmed)
}

/// Verifies that `candidate` exists on disk and its canonicalized path resides strictly
/// inside at least one of the trusted `allowed_roots` directories.
#[allow(dead_code)]
pub(crate) fn canonical_path_within_roots(
    candidate: &Path,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(candidate).with_context(|| {
        format!(
            "Whitelisted app path is unavailable: {}",
            candidate.display()
        )
    })?;
    let inside = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|canon_root| canonical.starts_with(&canon_root))
            .unwrap_or(false)
    });
    ensure!(
        inside,
        "Refusing to launch path outside trusted application directories: {}",
        canonical.display()
    );
    Ok(canonical)
}

/// Ensures every popup window with `owner_id == None` is linked to the frontmost
/// top-level window of the same `pid` when available, so context menus, dropdowns,
/// and transient dialogs always project cleanly alongside their owning window.
#[allow(dead_code)]
pub(crate) fn assign_popup_owners(windows: &mut [CoherenceWindowDescriptor]) {
    let mut primary_by_pid: HashMap<u32, u64> = HashMap::new();
    for win in windows.iter() {
        if !win.is_popup && win.pid != 0 {
            primary_by_pid.entry(win.pid).or_insert(win.window_id);
        }
    }
    for win in windows.iter_mut() {
        if win.is_popup && win.owner_id.is_none() && win.pid != 0 {
            if let Some(&owner_id) = primary_by_pid.get(&win.pid)
                && owner_id != win.window_id
            {
                win.owner_id = Some(owner_id);
            }
        }
    }
}

/// Drops full-screen/near-full-screen popups (such as IME/overlay hosts) and orphan popups
/// without a visible top-level owner (except compact system context menus), then re-indexes `z_order`.
#[allow(dead_code)]
pub(crate) fn prune_degenerate_popups(
    windows: &mut Vec<CoherenceWindowDescriptor>,
    screen_width: u32,
    screen_height: u32,
) {
    let visible_top_level_ids: HashSet<u64> = windows
        .iter()
        .filter(|w| !w.is_popup && w.state != CoherenceWindowState::Minimized)
        .map(|w| w.window_id)
        .collect();

    windows.retain(|w| {
        if !w.is_popup {
            return true;
        }
        let is_near_fullscreen = screen_width > 0
            && screen_height > 0
            && (w.bounds.width as u64) * 100 >= (screen_width as u64) * 85
            && (w.bounds.height as u64) * 100 >= (screen_height as u64) * 85;
        if is_near_fullscreen {
            return false;
        }
        let has_visible_owner = w
            .owner_id
            .is_some_and(|oid| visible_top_level_ids.contains(&oid));
        let is_compact_menu = w.title == "Menu"
            && (screen_width == 0 || w.bounds.width <= screen_width / 2)
            && (screen_height == 0 || w.bounds.height <= screen_height * 80 / 100);
        has_visible_owner || is_compact_menu
    });

    for (idx, w) in windows.iter_mut().enumerate() {
        w.z_order = idx as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_coordinate_roundtrip_handles_secondary_display_offsets() {
        let monitor = Some((1920, -180, 2560, 1440));
        let rel = normalize_window_rect_to_monitor(2040, -100, 1200, 800, monitor);
        assert_eq!(
            rel,
            CoherenceWindowRect {
                x: 120,
                y: 80,
                width: 1200,
                height: 800,
            }
        );
        let (vx, vy, vw, vh) = monitor_relative_to_virtual_rect(rel, monitor);
        assert_eq!((vx, vy, vw, vh), (2040, -100, 1200, 800));
    }

    #[test]
    fn app_whitelist_rejects_arbitrary_command_injection() {
        let allowed = vec![CoherenceAppEntry {
            id: "/Applications/Terminal.app".into(),
            name: "Terminal".into(),
            exec_hint: "Terminal.app".into(),
        }];
        assert_eq!(
            resolve_whitelisted_app("/Applications/Terminal.app", &allowed)
                .map(|e| e.name.as_str()),
            Some("Terminal")
        );
        assert!(resolve_whitelisted_app("cmd.exe /c calc", &allowed).is_none());
        assert!(resolve_whitelisted_app("/bin/sh -c id", &allowed).is_none());
        assert!(resolve_whitelisted_app("", &allowed).is_none());
        assert!(resolve_whitelisted_app("/Applications/Terminal.app\0bad", &allowed).is_none());
    }

    #[test]
    fn canonical_path_within_roots_blocks_traversal() {
        let base = std::env::temp_dir().join(format!(
            "remoters-coherence-root-test-{}",
            std::process::id()
        ));
        let trusted = base.join("trusted");
        let outside = base.join("outside");
        let _ = std::fs::create_dir_all(&trusted);
        let _ = std::fs::create_dir_all(&outside);
        let good = trusted.join("demo.lnk");
        let bad = outside.join("evil.lnk");
        let _ = std::fs::write(&good, b"ok");
        let _ = std::fs::write(&bad, b"no");

        assert!(canonical_path_within_roots(&good, std::slice::from_ref(&trusted)).is_ok());
        assert!(canonical_path_within_roots(&bad, std::slice::from_ref(&trusted)).is_err());
        let traversal = trusted.join("..").join("outside").join("evil.lnk");
        assert!(canonical_path_within_roots(&traversal, std::slice::from_ref(&trusted)).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn assign_popup_owners_links_same_pid_menus_and_dialogs() {
        let mut windows = vec![
            CoherenceWindowDescriptor {
                window_id: 10,
                owner_id: None,
                pid: 4242,
                title: "Context Menu".into(),
                app_name: "Code".into(),
                bounds: CoherenceWindowRect {
                    x: 300,
                    y: 260,
                    width: 220,
                    height: 180,
                },
                atlas_rect: None,
                z_order: 0,
                state: CoherenceWindowState::Normal,
                is_popup: true,
                is_focused: false,
            },
            CoherenceWindowDescriptor {
                window_id: 1,
                owner_id: None,
                pid: 4242,
                title: "main.rs — Code".into(),
                app_name: "Code".into(),
                bounds: CoherenceWindowRect {
                    x: 100,
                    y: 80,
                    width: 1200,
                    height: 820,
                },
                atlas_rect: None,
                z_order: 1,
                state: CoherenceWindowState::Normal,
                is_popup: false,
                is_focused: true,
            },
        ];
        assign_popup_owners(&mut windows);
        assert_eq!(windows[0].owner_id, Some(1));
        assert_eq!(windows[1].owner_id, None);
    }

    #[test]
    fn dpi_scaling_normalizes_and_roundtrips_physical_windows_rects() {
        assert_eq!(scale_screen_div(3840, 2160, 1.5), (2560, 1440));
        assert_eq!(scale_screen_div(3840, 2160, 2.0), (1920, 1080));

        let physical = CoherenceWindowRect {
            x: 300,
            y: 150,
            width: 1800,
            height: 1200,
        };
        let logical = scale_rect_div(physical, 1.5);
        assert_eq!(
            logical,
            CoherenceWindowRect {
                x: 200,
                y: 100,
                width: 1200,
                height: 800,
            }
        );
        assert_eq!(scale_rect_mul(logical, 1.5), physical);
    }

    #[test]
    fn prune_degenerate_popups_drops_fullscreen_and_orphan_overlays_while_keeping_owned_menus() {
        let make_win = |window_id: u64,
                        owner_id: Option<u64>,
                        title: &str,
                        app_name: &str,
                        width: u32,
                        height: u32,
                        state: CoherenceWindowState,
                        is_popup: bool,
                        z_order: u32| CoherenceWindowDescriptor {
            window_id,
            owner_id,
            pid: if window_id == 900 { 900 } else { 100 },
            title: title.into(),
            app_name: app_name.into(),
            bounds: CoherenceWindowRect {
                x: 0,
                y: 0,
                width,
                height,
            },
            atlas_rect: None,
            z_order,
            state,
            is_popup,
            is_focused: window_id == 1,
        };

        let mut windows = vec![
            // Visible top-level window
            make_win(
                1,
                None,
                "WindowsTerminal",
                "WindowsTerminal",
                1156,
                618,
                CoherenceWindowState::Normal,
                false,
                0,
            ),
            // Minimized top-level window
            make_win(
                2,
                None,
                "Explorer",
                "explorer",
                800,
                600,
                CoherenceWindowState::Minimized,
                false,
                1,
            ),
            // Fullscreen popup even with a valid owner -> MUST be dropped
            make_win(
                10,
                Some(1),
                "TextInputHost",
                "TextInputHost",
                2560,
                1440,
                CoherenceWindowState::Normal,
                true,
                2,
            ),
            // Unowned TextInputHost popup -> MUST be dropped
            make_win(
                11,
                None,
                "TextInputHost",
                "TextInputHost",
                600,
                400,
                CoherenceWindowState::Normal,
                true,
                3,
            ),
            // Popup whose owner is minimized -> MUST be dropped
            make_win(
                12,
                Some(2),
                "MinimizedChildPopup",
                "explorer",
                240,
                180,
                CoherenceWindowState::Normal,
                true,
                4,
            ),
            // Owned dropdown popup -> MUST be kept
            make_win(
                13,
                Some(1),
                "Dropdown",
                "WindowsTerminal",
                240,
                180,
                CoherenceWindowState::Normal,
                true,
                5,
            ),
            // Compact system "Menu" popup -> MUST be kept
            make_win(
                14,
                None,
                "Menu",
                "explorer",
                200,
                260,
                CoherenceWindowState::Normal,
                true,
                6,
            ),
        ];

        prune_degenerate_popups(&mut windows, 2560, 1440);
        let ids: Vec<u64> = windows.iter().map(|w| w.window_id).collect();
        assert_eq!(ids, vec![1, 2, 13, 14]);
        let z_orders: Vec<u32> = windows.iter().map(|w| w.z_order).collect();
        assert_eq!(z_orders, vec![0, 1, 2, 3]);
    }
}
