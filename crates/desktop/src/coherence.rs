use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::Modifiers;
use remoters_core::{
    CoherenceAppEntry, CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState,
};

use crate::platform::VideoFrame;

pub(crate) use remoters_desktop_engine::coherence_runtime::*;

/// Automatically translates `Cmd <-> Ctrl` modifiers when controlling across macOS <-> Windows/Linux
/// in Coherence Mode so native shortcuts (`Cmd+C`/`Cmd+V`/`Cmd+S`/`Cmd+W`) feel seamless.
pub(crate) fn translate_coherence_modifiers(
    mut modifiers: Modifiers,
    client_is_macos: bool,
    host_os: RemoteHostOs,
) -> Modifiers {
    let should_swap = (client_is_macos
        && matches!(host_os, RemoteHostOs::Windows | RemoteHostOs::Linux))
        || (!client_is_macos && host_os == RemoteHostOs::Macos);
    if should_swap {
        std::mem::swap(&mut modifiers.platform, &mut modifiers.control);
    }
    modifiers
}

/// Client-side Coherence Mode state attached to a `Viewer` ONLY while Coherence Mode is active.
pub(crate) struct CoherenceClientState {
    pub(crate) generation: u64,
    pub(crate) screen_width: u32,
    pub(crate) screen_height: u32,
    pub(crate) windows: Vec<CoherenceWindowDescriptor>,
    pub(crate) apps: Vec<CoherenceAppEntry>,
    pub(crate) apps_loading: bool,
    pub(crate) launcher_open: bool,
    pub(crate) host_os: RemoteHostOs,
    pub(crate) fixture_mode: bool,
    pub(crate) shared: Arc<Mutex<CoherenceSharedViewState>>,
    pub(crate) projected_windows:
        HashMap<u64, gpui::WindowHandle<crate::ui::coherence_window::CoherenceWindowView>>,
}

impl CoherenceClientState {
    pub(crate) fn new(session_title: String, can_control: bool, host_os: RemoteHostOs) -> Self {
        Self {
            generation: 0,
            screen_width: 1920,
            screen_height: 1080,
            windows: Vec::new(),
            apps: Vec::new(),
            apps_loading: true,
            launcher_open: false,
            host_os,
            fixture_mode: false,
            shared: Arc::new(Mutex::new(CoherenceSharedViewState::new(
                session_title,
                can_control,
                host_os,
            ))),
            projected_windows: HashMap::new(),
        }
    }

    /// Creates a deterministic synthetic multi-window Coherence fixture for `--ui-fixture session-coherence`.
    pub(crate) fn fixture(session_title: String) -> Self {
        let windows = vec![
            CoherenceWindowDescriptor {
                window_id: 1001,
                owner_id: None,
                pid: 4100,
                title: "coherence.rs — Visual Studio Code".into(),
                app_name: "Code".into(),
                bounds: CoherenceWindowRect {
                    x: 42,
                    y: 44,
                    width: 620,
                    height: 390,
                },
                atlas_rect: None,
                z_order: 0,
                state: CoherenceWindowState::Normal,
                is_popup: false,
                is_focused: true,
            },
            CoherenceWindowDescriptor {
                window_id: 1002,
                owner_id: Some(1001),
                pid: 4100,
                title: "Quick Actions".into(),
                app_name: "Code".into(),
                bounds: CoherenceWindowRect {
                    x: 410,
                    y: 138,
                    width: 210,
                    height: 148,
                },
                atlas_rect: None,
                z_order: 1,
                state: CoherenceWindowState::Normal,
                is_popup: true,
                is_focused: false,
            },
            CoherenceWindowDescriptor {
                window_id: 1003,
                owner_id: None,
                pid: 5220,
                title: "PowerShell — cargo test --workspace".into(),
                app_name: "Windows Terminal".into(),
                bounds: CoherenceWindowRect {
                    x: 440,
                    y: 250,
                    width: 470,
                    height: 270,
                },
                atlas_rect: None,
                z_order: 2,
                state: CoherenceWindowState::Normal,
                is_popup: false,
                is_focused: false,
            },
            CoherenceWindowDescriptor {
                window_id: 1004,
                owner_id: None,
                pid: 6310,
                title: "Architecture Spec — Notes".into(),
                app_name: "Notes".into(),
                bounds: CoherenceWindowRect {
                    x: 90,
                    y: 120,
                    width: 520,
                    height: 360,
                },
                atlas_rect: None,
                z_order: 3,
                state: CoherenceWindowState::Minimized,
                is_popup: false,
                is_focused: false,
            },
        ];
        let apps = vec![
            CoherenceAppEntry {
                id: "fixture:vscode".into(),
                name: "Visual Studio Code".into(),
                exec_hint: "Code.exe".into(),
            },
            CoherenceAppEntry {
                id: "fixture:terminal".into(),
                name: "Windows Terminal".into(),
                exec_hint: "wt.exe".into(),
            },
            CoherenceAppEntry {
                id: "fixture:browser".into(),
                name: "Microsoft Edge".into(),
                exec_hint: "msedge.exe".into(),
            },
            CoherenceAppEntry {
                id: "fixture:explorer".into(),
                name: "File Explorer".into(),
                exec_hint: "explorer.exe".into(),
            },
            CoherenceAppEntry {
                id: "fixture:figma".into(),
                name: "Figma Desktop".into(),
                exec_hint: "Figma.exe".into(),
            },
            CoherenceAppEntry {
                id: "fixture:notes".into(),
                name: "Notepad".into(),
                exec_hint: "notepad.exe".into(),
            },
        ];
        let shared = Arc::new(Mutex::new(CoherenceSharedViewState::new(
            session_title,
            true,
            RemoteHostOs::Windows,
        )));
        {
            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.screen_width = 1920;
            guard.screen_height = 1080;
            guard.focused_window_id = Some(1001);
            for w in &windows {
                guard.windows.insert(w.window_id, w.clone());
            }
        }
        Self {
            generation: 7,
            screen_width: 1920,
            screen_height: 1080,
            windows,
            apps,
            apps_loading: false,
            launcher_open: true,
            host_os: RemoteHostOs::Windows,
            fixture_mode: true,
            shared,
            projected_windows: HashMap::new(),
        }
    }

    pub(crate) fn update_frame(&self, frame: &VideoFrame, _frame_seq: u64) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.frame = Some(CoherenceFrameSnapshot::from_video_frame(frame));
    }

    pub(crate) fn apply_snapshot(
        &mut self,
        generation: u64,
        screen_width: u32,
        screen_height: u32,
        atlas_width: Option<u32>,
        atlas_height: Option<u32>,
        windows: Vec<CoherenceWindowDescriptor>,
    ) -> bool {
        if generation < self.generation && self.generation != 0 {
            return false;
        }
        self.generation = generation;
        self.screen_width = screen_width.max(1);
        self.screen_height = screen_height.max(1);
        let focused = windows
            .iter()
            .find(|w| w.is_focused && w.state != CoherenceWindowState::Minimized)
            .map(|w| w.window_id);
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.screen_width = self.screen_width;
            guard.screen_height = self.screen_height;
            guard.atlas_width = atlas_width;
            guard.atlas_height = atlas_height;
            guard.focused_window_id = focused;
            let now = Instant::now();
            guard
                .suppress_host_bounds_until
                .retain(|_, until| *until > now);
            let mut next_map = HashMap::with_capacity(windows.len());
            for w in &windows {
                if let Some(prev) = guard.windows.get(&w.window_id) {
                    let dx = w.bounds.x - prev.bounds.x;
                    let dy = w.bounds.y - prev.bounds.y;
                    if dx != 0 || dy != 0 {
                        let entry = guard.host_deltas.entry(w.window_id).or_insert((0, 0));
                        entry.0 += dx;
                        entry.1 += dy;
                    }
                }
                next_map.insert(w.window_id, w.clone());
            }
            guard
                .local_origins
                .retain(|id, _| next_map.contains_key(id));
            guard
                .projection_scales
                .retain(|id, _| next_map.contains_key(id));
            guard.host_deltas.retain(|id, _| next_map.contains_key(id));
            guard.windows = next_map;
        }
        self.windows = windows;
        true
    }

    pub(crate) fn apply_apps_list(&mut self, apps: Vec<CoherenceAppEntry>) {
        if self.host_os == RemoteHostOs::Unknown {
            let inferred = infer_remote_host_os(None, &apps);
            if inferred != RemoteHostOs::Unknown {
                self.host_os = inferred;
                self.shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .host_os = inferred;
            }
        }
        self.apps = apps;
        self.apps_loading = false;
    }

    pub(crate) fn visible_window_count(&self) -> usize {
        self.windows
            .iter()
            .filter(|w| !w.is_popup && w.state != CoherenceWindowState::Minimized)
            .count()
    }

    pub(crate) fn top_level_windows(&self) -> Vec<&CoherenceWindowDescriptor> {
        self.windows.iter().filter(|w| !w.is_popup).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use remoters_desktop_engine::platform::coherence::CoherencePlatformSnapshot;

    use super::*;

    fn sample_win(
        id: u64,
        owner_id: Option<u64>,
        pid: u32,
        is_popup: bool,
        state: CoherenceWindowState,
    ) -> CoherenceWindowDescriptor {
        CoherenceWindowDescriptor {
            window_id: id,
            owner_id,
            pid,
            title: format!("Window {id}"),
            app_name: "Demo".into(),
            bounds: CoherenceWindowRect {
                x: 100,
                y: 80,
                width: 640,
                height: 480,
            },
            atlas_rect: None,
            z_order: id as u32,
            state,
            is_popup,
            is_focused: id == 1,
        }
    }

    #[test]
    fn surface_crop_placement_and_pointer_mapping_are_exact_inverses() {
        let rect = CoherenceWindowRect {
            x: 320,
            y: 180,
            width: 800,
            height: 600,
        };
        let placement =
            compute_surface_crop_placement(rect, 1920, 1080, 1920, 1080, 800.0, 600.0).unwrap();
        assert!((placement.offset_x - (-320.0)).abs() < 1e-4);
        assert!((placement.offset_y - (-180.0)).abs() < 1e-4);
        assert!((placement.draw_w - 1920.0).abs() < 1e-4);
        assert!((placement.draw_h - 1080.0).abs() < 1e-4);

        // Scaled frame (e.g. 2560x1440 screen streamed at 1280x720 into a 400x300 canvas).
        let scaled =
            compute_surface_crop_placement(rect, 2560, 1440, 1280, 720, 400.0, 300.0).unwrap();
        assert!((scaled.offset_x - (-160.0)).abs() < 1e-4);
        assert!((scaled.offset_y - (-90.0)).abs() < 1e-4);
        assert!((scaled.draw_w - 1280.0).abs() < 1e-4);
        assert!((scaled.draw_h - 720.0).abs() < 1e-4);

        // Pointer at center of projected window maps to exact center of remote window on host screen.
        let (nx, ny) = map_window_local_to_host_normalized(
            rect, 1920, 1080, 400.0, 300.0, 800.0, 600.0, false,
        )
        .unwrap();
        assert!((nx - (720.0 / 1920.0)).abs() < 1e-5);
        assert!((ny - (480.0 / 1080.0)).abs() < 1e-5);
    }

    #[test]
    fn reconcile_projects_multi_window_plus_popups_and_tracks_minimized() {
        let windows = vec![
            sample_win(1, None, 100, false, CoherenceWindowState::Normal),
            sample_win(2, Some(1), 100, true, CoherenceWindowState::Normal), // context menu
            sample_win(3, None, 200, false, CoherenceWindowState::Normal),
            sample_win(4, None, 300, false, CoherenceWindowState::Minimized),
            sample_win(5, Some(4), 300, true, CoherenceWindowState::Normal), // popup of minimized owner
        ];
        let mut open = HashSet::new();
        open.insert(1);
        open.insert(99); // closed remotely

        let plan = reconcile_projected_windows(&windows, &open);
        assert_eq!(plan.to_close, vec![99]);
        assert_eq!(plan.to_update.len(), 1);
        assert_eq!(plan.to_update[0].descriptor.window_id, 1);
        assert_eq!(plan.to_update[0].chrome_height, COHERENCE_WINDOW_CHROME_H);

        // Window 2 (popup with visible owner 1) and window 3 (second top-level app) open.
        // Window 5 (popup whose owner 4 is minimized) is NOT opened.
        let opened_ids: Vec<(u64, u32)> = plan
            .to_open
            .iter()
            .map(|s| (s.descriptor.window_id, s.chrome_height))
            .collect();
        assert_eq!(opened_ids, vec![(2, 0), (3, COHERENCE_WINDOW_CHROME_H)]);
        assert_eq!(plan.minimized.len(), 1);
        assert_eq!(plan.minimized[0].window_id, 4);
    }

    #[test]
    fn modifier_translation_swaps_cmd_ctrl_across_macos_and_windows() {
        let cmd_c = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        let mac_to_win = translate_coherence_modifiers(cmd_c, true, RemoteHostOs::Windows);
        assert!(mac_to_win.control);
        assert!(!mac_to_win.platform);

        let mac_to_mac = translate_coherence_modifiers(cmd_c, true, RemoteHostOs::Macos);
        assert!(mac_to_mac.platform);
        assert!(!mac_to_mac.control);

        let ctrl_c = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let win_to_mac = translate_coherence_modifiers(ctrl_c, false, RemoteHostOs::Macos);
        assert!(win_to_mac.platform);
        assert!(!win_to_mac.control);
    }

    #[test]
    fn snapshot_diff_suppresses_identical_updates() {
        let s1 = CoherencePlatformSnapshot {
            screen_width: 1920,
            screen_height: 1080,
            atlas_width: None,
            atlas_height: None,
            windows: vec![sample_win(
                1,
                None,
                100,
                false,
                CoherenceWindowState::Normal,
            )],
        };
        assert!(snapshot_differs(None, &s1));
        assert!(!snapshot_differs(Some(&s1), &s1));

        let mut s2 = s1.clone();
        s2.windows[0].bounds.x += 12;
        assert!(snapshot_differs(Some(&s1), &s2));
    }

    #[test]
    fn infer_remote_host_os_detects_from_platform_and_app_entries() {
        assert_eq!(
            infer_remote_host_os(Some("windows"), &[]),
            RemoteHostOs::Windows
        );
        assert_eq!(
            infer_remote_host_os(Some("macos"), &[]),
            RemoteHostOs::Macos
        );
        assert_eq!(
            infer_remote_host_os(
                None,
                &[CoherenceAppEntry {
                    id: "C:\\ProgramData\\Start Menu\\Code.lnk".into(),
                    name: "Code".into(),
                    exec_hint: "Code.lnk".into(),
                }]
            ),
            RemoteHostOs::Windows
        );
        assert_eq!(
            infer_remote_host_os(
                None,
                &[CoherenceAppEntry {
                    id: "/Applications/Safari.app".into(),
                    name: "Safari".into(),
                    exec_hint: "Safari.app".into(),
                }]
            ),
            RemoteHostOs::Macos
        );
    }

    #[test]
    fn projected_geometry_fits_1_to_1_and_clamps_uniformly_without_distortion() {
        let small = CoherenceWindowRect {
            x: 100,
            y: 80,
            width: 960,
            height: 640,
        };
        let fit = compute_projected_window_geometry(
            small,
            1512.0,
            982.0,
            COHERENCE_WINDOW_CHROME_H,
            false,
        );
        assert!((fit.scale - 1.0).abs() < 1e-5);
        assert_eq!((fit.width as u32, fit.height as u32), (960, 640));

        // 4K 16:9 remote window projected onto a 1440x900 client screen scales uniformly.
        let oversized = CoherenceWindowRect {
            x: 0,
            y: 0,
            width: 3200,
            height: 1800,
        };
        let clamped = compute_projected_window_geometry(
            oversized,
            1440.0,
            900.0,
            COHERENCE_WINDOW_CHROME_H,
            false,
        );
        assert!(clamped.scale < 1.0 && clamped.scale >= 0.25);
        assert!(clamped.width <= 1400.0);
        assert!(clamped.height <= (900.0 - 60.0 - COHERENCE_WINDOW_CHROME_H as f32));
        let ratio = clamped.width / clamped.height;
        assert!((ratio - (16.0 / 9.0)).abs() < 0.02);
    }

    #[test]
    fn apply_snapshot_never_overrides_authoritative_host_bounds_and_tracks_deltas() {
        let mut client = CoherenceClientState::new("Studio".into(), true, RemoteHostOs::Macos);
        let mut w1 = sample_win(10, None, 100, false, CoherenceWindowState::Normal);
        assert!(client.apply_snapshot(1, 1920, 1080, None, None, vec![w1.clone()]));
        {
            let mut guard = client.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .suppress_host_bounds_until
                .insert(10, Instant::now() + LOCAL_DRAG_SUPPRESS_WINDOW);
        }

        // Authoritative host bounds update even while local resize suppression is active.
        w1.bounds.x = 240;
        w1.bounds.y = 180;
        w1.bounds.width = 1024;
        assert!(client.apply_snapshot(2, 1920, 1080, None, None, vec![w1]));
        let guard = client.shared.lock().unwrap_or_else(|e| e.into_inner());
        let stored = guard.windows.get(&10).unwrap();
        assert_eq!(stored.bounds.x, 240);
        assert_eq!(stored.bounds.y, 180);
        assert_eq!(stored.bounds.width, 1024);
        assert_eq!(guard.host_deltas.get(&10), Some(&(140, 100)));
    }
}
