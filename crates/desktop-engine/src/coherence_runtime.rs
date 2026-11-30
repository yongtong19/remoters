//! Coherence Mode — host window tracker controller and client multi-window desktop fusion engine.
//!
//! Zero-cost design:
//! - On the host, [`HostCoherenceController`] is instantiated lazily (`Option<HostCoherenceController>`)
//!   ONLY when at least one connected peer enables Coherence Mode or queries `ListApps`, and is
//!   torn down immediately when all coherence peers exit or disconnect.
//! - On the client, [`CoherenceClientState`] is held as `Option<CoherenceClientState>` on `Viewer`
//!   (`None` by default) so unused sessions allocate 0 extra GPUI windows, 0 timers, and 0 buffers.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use remoters_core::{
    CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
    CoherenceWindowRect, CoherenceWindowState, session::AuxSender,
};
use tokio::{sync::Notify, task::JoinHandle};

use crate::{
    coherence_atlas::{CoherenceAtlasBridge, select_atlas_targets},
    platform::{
        VideoFrame,
        coherence::{CoherenceBackend, CoherencePlatformSnapshot},
    },
};

/// Idle polling cadence while Coherence Mode is active (~12.5 Hz).
const HOST_POLL_IDLE: Duration = Duration::from_millis(80);
/// High-frequency polling cadence during active pointer drags / window motion (~60 Hz).
const HOST_POLL_ACTIVE: Duration = Duration::from_millis(16);
/// Duration to stay in high-frequency polling after pointer drag or snapshot motion.
const HOST_FAST_TRACK_WINDOW: Duration = Duration::from_millis(450);
/// Minimum interval between wake nudges triggered by pointer motion.
const HOST_NUDGE_MIN_INTERVAL: Duration = Duration::from_millis(16);
/// Hard cap on simultaneous native GPUI windows projected on the client.
pub const MAX_PROJECTED_WINDOWS: usize = 32;
/// Grace window after a local resize during which host echo resize is suppressed.
pub const LOCAL_DRAG_SUPPRESS_WINDOW: Duration = Duration::from_millis(280);
/// Minimum interval between outbound `MoveResizeWindow` updates while resizing.
pub const MOVE_RESIZE_THROTTLE: Duration = Duration::from_millis(33);

// ============================================================================
// Host Coherence Controller (zero-cost when unused)
// ============================================================================

struct HostCoherenceShared {
    backend: Arc<dyn CoherenceBackend>,
    monitor_bounds: Arc<Mutex<Option<(i32, i32, u32, u32)>>>,
    atlas_bridge: Option<Arc<CoherenceAtlasBridge>>,
    peers: Mutex<HashMap<u64, AuxSender>>,
    pending_full_peers: Mutex<HashSet<u64>>,
    cached_apps: Mutex<Vec<CoherenceAppEntry>>,
    fast_until: Mutex<Option<Instant>>,
    last_nudge: Mutex<Option<Instant>>,
    command_gate: tokio::sync::Mutex<()>,
    pending_move_resize: Mutex<HashMap<u64, CoherenceWindowRect>>,
    stop: AtomicBool,
    generation: AtomicU64,
    wake: Notify,
}

/// Host-side Coherence Mode controller managing a single diffed window tracker loop
/// shared across all connected peers that have enabled Coherence Mode.
pub struct HostCoherenceController {
    shared: Arc<HostCoherenceShared>,
    tracker_task: Option<JoinHandle<()>>,
}

impl HostCoherenceController {
    pub fn new(
        backend: Arc<dyn CoherenceBackend>,
        monitor_bounds: Arc<Mutex<Option<(i32, i32, u32, u32)>>>,
    ) -> Self {
        Self::new_with_atlas(backend, monitor_bounds, None)
    }

    pub fn new_with_atlas(
        backend: Arc<dyn CoherenceBackend>,
        monitor_bounds: Arc<Mutex<Option<(i32, i32, u32, u32)>>>,
        atlas_bridge: Option<Arc<CoherenceAtlasBridge>>,
    ) -> Self {
        Self {
            shared: Arc::new(HostCoherenceShared {
                backend,
                monitor_bounds,
                atlas_bridge,
                peers: Mutex::new(HashMap::new()),
                pending_full_peers: Mutex::new(HashSet::new()),
                cached_apps: Mutex::new(Vec::new()),
                fast_until: Mutex::new(None),
                last_nudge: Mutex::new(None),
                command_gate: tokio::sync::Mutex::new(()),
                pending_move_resize: Mutex::new(HashMap::new()),
                stop: AtomicBool::new(false),
                generation: AtomicU64::new(0),
                wake: Notify::new(),
            }),
            tracker_task: None,
        }
    }

    pub fn is_active(&self) -> bool {
        !self
            .shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Registers `peer_id` as an active coherence viewer, sends `ModeChanged { enabled: true }`,
    /// and ensures the single diffed background tracker task is running.
    pub fn enable_peer(&mut self, peer_id: u64, aux: AuxSender) {
        self.shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer_id, aux.clone());
        self.shared
            .pending_full_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer_id);
        self.shared.stop.store(false, Ordering::Release);

        tokio::spawn(async move {
            let _ = aux
                .send_coherence_event(&CoherenceHostEvent::ModeChanged { enabled: true })
                .await;
        });

        if self.tracker_task.is_none() {
            self.tracker_task = Some(tokio::spawn(run_host_tracker(self.shared.clone())));
        }
        self.shared.wake.notify_one();
    }

    /// Unregisters `peer_id` when it disables Coherence Mode (`notify_peer == true`)
    /// or disconnects (`notify_peer == false`). Stops the tracker immediately when no
    /// active coherence peers remain. Returns `true` when zero coherence peers remain.
    pub fn disable_peer(&mut self, peer_id: u64, notify_peer: bool) -> bool {
        let removed = self
            .shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer_id);
        self.shared
            .pending_full_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer_id);
        if notify_peer && let Some(aux) = removed {
            tokio::spawn(async move {
                let _ = aux
                    .send_coherence_event(&CoherenceHostEvent::ModeChanged { enabled: false })
                    .await;
            });
        }
        let empty = !self.is_active();
        if empty {
            self.stop_tracker();
        }
        empty
    }

    /// Enumerates launchable apps on a blocking worker, updates the host whitelist,
    /// and sends `CoherenceHostEvent::AppsList` back to the requesting peer.
    pub fn list_apps_for_peer(&self, aux: AuxSender) {
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let backend = shared.backend.clone();
            let apps = tokio::task::spawn_blocking(move || backend.list_apps())
                .await
                .ok()
                .and_then(|res| res.ok())
                .unwrap_or_default();
            *shared.cached_apps.lock().unwrap_or_else(|e| e.into_inner()) = apps.clone();
            let _ = aux
                .send_coherence_event(&CoherenceHostEvent::AppsList { apps })
                .await;
        });
    }

    /// Boosts host window snapshot tracking to ~60Hz briefly during active pointer drags.
    pub fn notify_pointer_activity(&self) {
        let now = Instant::now();
        *self
            .shared
            .fast_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(now + HOST_FAST_TRACK_WINDOW);
        let should_wake = {
            let mut last = self
                .shared
                .last_nudge
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if last
                .is_none_or(|prev| now.saturating_duration_since(prev) >= HOST_NUDGE_MIN_INTERVAL)
            {
                *last = Some(now);
                true
            } else {
                false
            }
        };
        if should_wake {
            self.shared.wake.notify_one();
        }
    }

    /// Executes a validated mutating coherence command sequentially through `command_gate`
    /// with latest-wins coalescing for `MoveResizeWindow`, then nudges the tracker.
    pub fn execute_mutating_command(&self, cmd: CoherenceViewerCommand) {
        let shared = self.shared.clone();
        if let CoherenceViewerCommand::MoveResizeWindow { window_id, bounds } = &cmd {
            shared
                .pending_move_resize
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(*window_id, *bounds);
        }
        tokio::spawn(async move {
            let _gate = shared.command_gate.lock().await;
            let cmd = match cmd {
                CoherenceViewerCommand::MoveResizeWindow { window_id, .. } => {
                    let Some(latest_bounds) = shared
                        .pending_move_resize
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&window_id)
                    else {
                        return;
                    };
                    CoherenceViewerCommand::MoveResizeWindow {
                        window_id,
                        bounds: latest_bounds,
                    }
                }
                other => other,
            };

            let backend = shared.backend.clone();
            let bounds = *shared
                .monitor_bounds
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let allowed_apps = if matches!(cmd, CoherenceViewerCommand::LaunchApp { .. }) {
                let cached = shared
                    .cached_apps
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if cached.is_empty() {
                    let b = backend.clone();
                    let fresh = tokio::task::spawn_blocking(move || b.list_apps())
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .unwrap_or_default();
                    *shared.cached_apps.lock().unwrap_or_else(|e| e.into_inner()) = fresh.clone();
                    fresh
                } else {
                    cached
                }
            } else {
                Vec::new()
            };

            let result = tokio::task::spawn_blocking(move || match cmd {
                CoherenceViewerCommand::FocusWindow { window_id } => {
                    backend.focus_window(window_id)
                }
                CoherenceViewerCommand::MoveResizeWindow {
                    window_id,
                    bounds: rect,
                } => backend.move_resize_window(window_id, rect, bounds),
                CoherenceViewerCommand::SetWindowState { window_id, state } => {
                    backend.set_window_state(window_id, state)
                }
                CoherenceViewerCommand::CloseWindow { window_id } => {
                    backend.close_window(window_id)
                }
                CoherenceViewerCommand::LaunchApp { app_id } => {
                    backend.launch_app(&app_id, &allowed_apps)
                }
                CoherenceViewerCommand::SetMode { .. } | CoherenceViewerCommand::ListApps => Ok(()),
            })
            .await;
            if let Ok(Err(err)) = result {
                eprintln!("Coherence host command error: {err:#}");
            }
            *shared.fast_until.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Instant::now() + HOST_FAST_TRACK_WINDOW);
            shared.wake.notify_one();
        });
    }

    pub fn refresh_now(&self) {
        self.shared.wake.notify_one();
    }

    fn stop_tracker(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(bridge) = self.shared.atlas_bridge.as_ref() {
            bridge.deactivate();
        }
        self.shared.wake.notify_waiters();
        if let Some(handle) = self.tracker_task.take() {
            handle.abort();
        }
    }
}

impl Drop for HostCoherenceController {
    fn drop(&mut self) {
        self.stop_tracker();
    }
}

/// Evaluates whether a newly collected platform snapshot differs from the previous one.
pub fn snapshot_differs(
    previous: Option<&CoherencePlatformSnapshot>,
    next: &CoherencePlatformSnapshot,
) -> bool {
    match previous {
        None => true,
        Some(prev) => prev != next,
    }
}

async fn run_host_tracker(shared: Arc<HostCoherenceShared>) {
    let mut last_snapshot: Option<CoherencePlatformSnapshot> = None;
    let mut atlas_lru: Vec<u64> = Vec::new();
    let atlas_notify = shared.atlas_bridge.as_ref().map(|b| b.tracker_notify());

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        let peers_snapshot: Vec<(u64, AuxSender)> = shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&id, aux)| (id, aux.clone()))
            .collect();
        if peers_snapshot.is_empty() {
            break;
        }

        let monitor_bounds = *shared
            .monitor_bounds
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let backend = shared.backend.clone();
        let polled =
            tokio::task::spawn_blocking(move || backend.snapshot_windows(monitor_bounds)).await;

        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        if let Ok(Ok(mut next)) = polled {
            if let Some(bridge) = shared.atlas_bridge.as_ref() {
                let targets = select_atlas_targets(
                    &next.windows,
                    monitor_bounds,
                    next.screen_width,
                    next.screen_height,
                    &mut atlas_lru,
                );
                bridge.update_desired(!targets.is_empty(), targets);
                bridge.apply_to_snapshot(&mut next);
            }

            let changed = snapshot_differs(last_snapshot.as_ref(), &next);
            let pending_full: HashSet<u64> = {
                let mut guard = shared
                    .pending_full_peers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *guard)
            };

            if changed || !pending_full.is_empty() {
                if changed {
                    *shared.fast_until.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(Instant::now() + HOST_FAST_TRACK_WINDOW);
                }
                let generation = if changed {
                    shared.generation.fetch_add(1, Ordering::AcqRel) + 1
                } else {
                    shared.generation.load(Ordering::Acquire).max(1)
                };
                let event = CoherenceHostEvent::Snapshot {
                    generation,
                    screen_width: next.screen_width,
                    screen_height: next.screen_height,
                    atlas_width: next.atlas_width,
                    atlas_height: next.atlas_height,
                    windows: next.windows.clone(),
                };
                last_snapshot = Some(next);

                for (peer_id, aux) in peers_snapshot {
                    if changed || pending_full.contains(&peer_id) {
                        let ev = event.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_coherence_event(&ev).await;
                        });
                    }
                }
            }
        }

        let interval = {
            let now = Instant::now();
            if shared
                .fast_until
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|until| until > now)
            {
                HOST_POLL_ACTIVE
            } else {
                HOST_POLL_IDLE
            }
        };
        if let Some(notify) = atlas_notify.as_ref() {
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                _ = shared.wake.notified() => {}
                _ = notify.notified() => {}
            }
        } else {
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                _ = shared.wake.notified() => {}
            }
        }
    }

    if let Some(bridge) = shared.atlas_bridge.as_ref() {
        bridge.deactivate();
    }
}

// ============================================================================
// Client Multi-Window Fusion Engine & Pure Geometry / Input Helpers
// ============================================================================

/// Detected OS family of the remote host for automatic `Cmd <-> Ctrl` shortcut translation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RemoteHostOs {
    Windows,
    Macos,
    Linux,
    #[default]
    Unknown,
}

/// Infers remote host OS from device platform metadata or host-advertised app entries.
pub fn infer_remote_host_os(
    platform_hint: Option<&str>,
    apps: &[CoherenceAppEntry],
) -> RemoteHostOs {
    if let Some(raw) = platform_hint {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("win") {
            return RemoteHostOs::Windows;
        }
        if lower.contains("mac") || lower.contains("darwin") {
            return RemoteHostOs::Macos;
        }
        if lower.contains("linux") {
            return RemoteHostOs::Linux;
        }
    }
    for app in apps {
        let id_lower = app.id.to_ascii_lowercase();
        let hint_lower = app.exec_hint.to_ascii_lowercase();
        if id_lower.ends_with(".lnk")
            || hint_lower.ends_with(".lnk")
            || hint_lower.ends_with(".exe")
        {
            return RemoteHostOs::Windows;
        }
        if id_lower.ends_with(".app") || hint_lower.ends_with(".app") {
            return RemoteHostOs::Macos;
        }
        if id_lower.ends_with(".desktop") {
            return RemoteHostOs::Linux;
        }
    }
    RemoteHostOs::Unknown
}

pub struct ProjectedGeometry {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

/// Computes projected GPUI canvas dimensions `(width, height)` for a remote window.
/// Fits 1:1 in logical points by default and scales down uniformly only when larger than
/// the local usable desktop bounds, avoiding aspect-ratio distortion.
pub fn compute_projected_window_geometry(
    host_rect: CoherenceWindowRect,
    local_usable_w: f32,
    local_usable_h: f32,
    chrome_h: u32,
    is_popup: bool,
) -> ProjectedGeometry {
    let min_w = if is_popup { 24.0 } else { 140.0 };
    let min_h = if is_popup { 20.0 } else { 90.0 };
    let host_w = (host_rect.width as f32).max(min_w);
    let host_h = (host_rect.height as f32).max(min_h);
    let max_w = (local_usable_w - 40.0).max(min_w);
    let max_h = (local_usable_h - 60.0 - chrome_h as f32).max(min_h);

    let scale = if host_w > max_w || host_h > max_h {
        (max_w / host_w).min(max_h / host_h).clamp(0.25, 1.0)
    } else {
        1.0
    };
    ProjectedGeometry {
        width: (host_w * scale).round().max(min_w),
        height: (host_h * scale).round().max(min_h),
        scale,
    }
}

/// GPU surface draw placement for zero-copy cropping of a single remote window region
/// out of the shared session `VideoFrame`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceCropPlacement {
    pub offset_x: f32,
    pub offset_y: f32,
    pub draw_w: f32,
    pub draw_h: f32,
}

/// Computes the exact negative offset and scaled full-frame dimensions needed to paint
/// the shared session `VideoFrame` inside a clipped `canvas_w x canvas_h` Coherence window
/// so ONLY `window_rect` is visible (zero duplicate encoders, zero CPU readbacks).
pub fn compute_surface_crop_placement(
    window_rect: CoherenceWindowRect,
    screen_w: u32,
    screen_h: u32,
    frame_w: u32,
    frame_h: u32,
    canvas_w: f32,
    canvas_h: f32,
) -> Option<SurfaceCropPlacement> {
    if screen_w == 0
        || screen_h == 0
        || frame_w == 0
        || frame_h == 0
        || window_rect.width == 0
        || window_rect.height == 0
        || canvas_w <= 0.0
        || canvas_h <= 0.0
    {
        return None;
    }
    let sx = frame_w as f32 / screen_w as f32;
    let sy = frame_h as f32 / screen_h as f32;
    let fx = window_rect.x as f32 * sx;
    let fy = window_rect.y as f32 * sy;
    let fw = (window_rect.width as f32 * sx).max(1.0);
    let fh = (window_rect.height as f32 * sy).max(1.0);

    let scale_x = canvas_w / fw;
    let scale_y = canvas_h / fh;
    Some(SurfaceCropPlacement {
        offset_x: -fx * scale_x,
        offset_y: -fy * scale_y,
        draw_w: frame_w as f32 * scale_x,
        draw_h: frame_h as f32 * scale_y,
    })
}

/// Maps a local pointer or file-drop coordinate inside a projected Coherence window canvas
/// into normalized `(0.0..=1.0, 0.0..=1.0)` coordinates on the remote host display.
#[allow(clippy::too_many_arguments)]
pub fn map_window_local_to_host_normalized(
    window_rect: CoherenceWindowRect,
    screen_w: u32,
    screen_h: u32,
    local_x: f32,
    local_y: f32,
    canvas_w: f32,
    canvas_h: f32,
    clamp: bool,
) -> Option<(f32, f32)> {
    if screen_w == 0
        || screen_h == 0
        || window_rect.width == 0
        || window_rect.height == 0
        || canvas_w <= 0.0
        || canvas_h <= 0.0
    {
        return None;
    }
    let rx = local_x / canvas_w;
    let ry = local_y / canvas_h;
    if !clamp && (!(0.0..=1.0).contains(&rx) || !(0.0..=1.0).contains(&ry)) {
        return None;
    }
    let host_px_x = window_rect.x as f32 + rx.clamp(0.0, 1.0) * window_rect.width as f32;
    let host_px_y = window_rect.y as f32 + ry.clamp(0.0, 1.0) * window_rect.height as f32;
    let nx = host_px_x / screen_w as f32;
    let ny = host_px_y / screen_h as f32;
    if !clamp && (!(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny)) {
        return None;
    }
    Some((nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)))
}

/// Projected native GPUI window specification derived from a remote [`CoherenceWindowDescriptor`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedWindowSpec {
    pub descriptor: CoherenceWindowDescriptor,
    /// Height of the slim Coherence window header bar (`0` for borderless popups/menus).
    pub chrome_height: u32,
}

/// Diff plan returned by [`reconcile_projected_windows`] to synchronize native GPUI windows
/// with the latest host window snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CoherenceReconcilePlan {
    pub to_open: Vec<ProjectedWindowSpec>,
    pub to_update: Vec<ProjectedWindowSpec>,
    pub to_close: Vec<u64>,
    pub minimized: Vec<CoherenceWindowDescriptor>,
}

/// Standard slim header height (logical px) for projected top-level Coherence windows.
pub const COHERENCE_WINDOW_CHROME_H: u32 = 28;

/// Reconciles the latest host window snapshot against the currently open projected GPUI window IDs.
///
/// - Visible top-level remote windows (`!is_popup && state != Minimized`) become independent native
///   GPUI windows with a slim 28px Coherence control header.
/// - Same-process child/popup/context-menu/file-dialog windows (`is_popup == true`) whose owner
///   (by `owner_id` or `pid`) is visible are projected as borderless (`chrome_height = 0`) popups
///   at their exact screen coordinates so menus, dropdowns, and Save-As dialogs never disappear.
/// - Minimized windows are closed as native GPUI windows and returned in `minimized` so the
///   Coherence Bar can restore them with 1 click.
pub fn reconcile_projected_windows(
    windows: &[CoherenceWindowDescriptor],
    open_ids: &HashSet<u64>,
) -> CoherenceReconcilePlan {
    let mut plan = CoherenceReconcilePlan::default();
    let mut visible_top_ids: HashSet<u64> = HashSet::new();
    let mut visible_pids: HashSet<u32> = HashSet::new();

    for win in windows {
        if win.state == CoherenceWindowState::Minimized {
            if !win.is_popup {
                plan.minimized.push(win.clone());
            }
            continue;
        }
        if !win.is_popup && win.bounds.width >= 16 && win.bounds.height >= 16 {
            visible_top_ids.insert(win.window_id);
            if win.pid != 0 {
                visible_pids.insert(win.pid);
            }
        }
    }

    let mut desired: Vec<ProjectedWindowSpec> = Vec::new();
    let mut desired_ids: HashSet<u64> = HashSet::new();

    for win in windows {
        if desired.len() >= MAX_PROJECTED_WINDOWS {
            break;
        }
        if win.state == CoherenceWindowState::Minimized || win.window_id == 0 {
            continue;
        }
        if !win.is_popup {
            if win.bounds.width < 16 || win.bounds.height < 16 {
                continue;
            }
            if desired_ids.insert(win.window_id) {
                desired.push(ProjectedWindowSpec {
                    descriptor: win.clone(),
                    chrome_height: COHERENCE_WINDOW_CHROME_H,
                });
            }
        } else {
            if win.bounds.width < 8 || win.bounds.height < 8 {
                continue;
            }
            let owner_visible = win
                .owner_id
                .is_some_and(|oid| visible_top_ids.contains(&oid))
                || (win.pid != 0 && visible_pids.contains(&win.pid))
                || visible_top_ids.is_empty();
            if owner_visible && desired_ids.insert(win.window_id) {
                desired.push(ProjectedWindowSpec {
                    descriptor: win.clone(),
                    chrome_height: 0,
                });
            }
        }
    }

    for &existing_id in open_ids {
        if !desired_ids.contains(&existing_id) {
            plan.to_close.push(existing_id);
        }
    }
    plan.to_close.sort_unstable();

    for spec in desired {
        if open_ids.contains(&spec.descriptor.window_id) {
            plan.to_update.push(spec);
        } else {
            plan.to_open.push(spec);
        }
    }

    plan
}

/// Cloned handle to the latest decoded session GPU surface shared with all projected GPUI windows.
pub struct CoherenceFrameSnapshot {
    #[cfg(target_os = "windows")]
    pub surface: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    #[cfg(target_os = "macos")]
    pub surface: screencapturekit::cv::CVPixelBuffer,
    #[cfg(target_os = "linux")]
    pub surface: crate::platform::LinuxVideoSurface,
    pub width: u32,
    pub height: u32,
}

impl CoherenceFrameSnapshot {
    pub fn from_video_frame(frame: &VideoFrame) -> Self {
        Self {
            surface: frame.surface.clone(),
            width: frame.width,
            height: frame.height,
        }
    }
}

/// Shared state read by all open native [`crate::ui::coherence_window::CoherenceWindowView`] instances.
pub struct CoherenceSharedViewState {
    pub session_title: String,
    pub screen_width: u32,
    pub screen_height: u32,
    pub atlas_width: Option<u32>,
    pub atlas_height: Option<u32>,
    pub windows: HashMap<u64, CoherenceWindowDescriptor>,
    pub focused_window_id: Option<u64>,
    pub can_control: bool,
    pub host_os: RemoteHostOs,
    pub frame: Option<CoherenceFrameSnapshot>,
    pub suppress_host_bounds_until: HashMap<u64, Instant>,
    pub local_origins: HashMap<u64, (f32, f32)>,
    pub projection_scales: HashMap<u64, f32>,
    pub host_deltas: HashMap<u64, (i32, i32)>,
}

impl CoherenceSharedViewState {
    pub fn new(session_title: String, can_control: bool, host_os: RemoteHostOs) -> Self {
        Self {
            session_title,
            screen_width: 1920,
            screen_height: 1080,
            atlas_width: None,
            atlas_height: None,
            windows: HashMap::new(),
            focused_window_id: None,
            can_control,
            host_os,
            frame: None,
            suppress_host_bounds_until: HashMap::new(),
            local_origins: HashMap::new(),
            projection_scales: HashMap::new(),
            host_deltas: HashMap::new(),
        }
    }
}
