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

use gpui::Modifiers;
use remoters_core::{
    CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
    CoherenceWindowRect, CoherenceWindowState, session::AuxSender,
};
use tokio::{sync::Notify, task::JoinHandle};

use crate::platform::{
    VideoFrame,
    coherence::{CoherenceBackend, CoherencePlatformSnapshot},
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
pub(crate) const MAX_PROJECTED_WINDOWS: usize = 32;
/// Grace window after a local resize during which host echo resize is suppressed.
pub(crate) const LOCAL_DRAG_SUPPRESS_WINDOW: Duration = Duration::from_millis(280);
/// Minimum interval between outbound `MoveResizeWindow` updates while resizing.
pub(crate) const MOVE_RESIZE_THROTTLE: Duration = Duration::from_millis(33);

// ============================================================================
// Host Coherence Controller (zero-cost when unused)
// ============================================================================

struct HostCoherenceShared {
    backend: Arc<dyn CoherenceBackend>,
    monitor_bounds: Arc<Mutex<Option<(i32, i32, u32, u32)>>>,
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
pub(crate) struct HostCoherenceController {
    shared: Arc<HostCoherenceShared>,
    tracker_task: Option<JoinHandle<()>>,
}

impl HostCoherenceController {
    pub(crate) fn new(
        backend: Arc<dyn CoherenceBackend>,
        monitor_bounds: Arc<Mutex<Option<(i32, i32, u32, u32)>>>,
    ) -> Self {
        Self {
            shared: Arc::new(HostCoherenceShared {
                backend,
                monitor_bounds,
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

    pub(crate) fn is_active(&self) -> bool {
        !self
            .shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Registers `peer_id` as an active coherence viewer, sends `ModeChanged { enabled: true }`,
    /// and ensures the single diffed background tracker task is running.
    pub(crate) fn enable_peer(&mut self, peer_id: u64, aux: AuxSender) {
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
    pub(crate) fn disable_peer(&mut self, peer_id: u64, notify_peer: bool) -> bool {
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
    pub(crate) fn list_apps_for_peer(&self, aux: AuxSender) {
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
    pub(crate) fn notify_pointer_activity(&self) {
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
    pub(crate) fn execute_mutating_command(&self, cmd: CoherenceViewerCommand) {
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

    pub(crate) fn refresh_now(&self) {
        self.shared.wake.notify_one();
    }

    fn stop_tracker(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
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
pub(crate) fn snapshot_differs(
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

        if let Ok(Ok(next)) = polled {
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
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shared.wake.notified() => {}
        }
    }
}

// ============================================================================
// Client Multi-Window Fusion Engine & Pure Geometry / Input Helpers
// ============================================================================

/// Detected OS family of the remote host for automatic `Cmd <-> Ctrl` shortcut translation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RemoteHostOs {
    Windows,
    Macos,
    Linux,
    #[default]
    Unknown,
}

/// Infers remote host OS from device platform metadata or host-advertised app entries.
pub(crate) fn infer_remote_host_os(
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

/// Uniformly scaled projected GPUI window geometry preserving remote window aspect ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProjectedGeometry {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) scale: f32,
}

/// Computes projected GPUI canvas dimensions `(width, height)` for a remote window.
/// Fits 1:1 in logical points by default and scales down uniformly only when larger than
/// the local usable desktop bounds, avoiding aspect-ratio distortion.
pub(crate) fn compute_projected_window_geometry(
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
pub(crate) struct SurfaceCropPlacement {
    pub(crate) offset_x: f32,
    pub(crate) offset_y: f32,
    pub(crate) draw_w: f32,
    pub(crate) draw_h: f32,
}

/// Computes the exact negative offset and scaled full-frame dimensions needed to paint
/// the shared session `VideoFrame` inside a clipped `canvas_w x canvas_h` Coherence window
/// so ONLY `window_rect` is visible (zero duplicate encoders, zero CPU readbacks).
pub(crate) fn compute_surface_crop_placement(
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
pub(crate) fn map_window_local_to_host_normalized(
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
pub(crate) struct ProjectedWindowSpec {
    pub(crate) descriptor: CoherenceWindowDescriptor,
    /// Height of the slim Coherence window header bar (`0` for borderless popups/menus).
    pub(crate) chrome_height: u32,
}

/// Diff plan returned by [`reconcile_projected_windows`] to synchronize native GPUI windows
/// with the latest host window snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CoherenceReconcilePlan {
    pub(crate) to_open: Vec<ProjectedWindowSpec>,
    pub(crate) to_update: Vec<ProjectedWindowSpec>,
    pub(crate) to_close: Vec<u64>,
    pub(crate) minimized: Vec<CoherenceWindowDescriptor>,
}

/// Standard slim header height (logical px) for projected top-level Coherence windows.
pub(crate) const COHERENCE_WINDOW_CHROME_H: u32 = 28;

/// Reconciles the latest host window snapshot against the currently open projected GPUI window IDs.
///
/// - Visible top-level remote windows (`!is_popup && state != Minimized`) become independent native
///   GPUI windows with a slim 28px Coherence control header.
/// - Same-process child/popup/context-menu/file-dialog windows (`is_popup == true`) whose owner
///   (by `owner_id` or `pid`) is visible are projected as borderless (`chrome_height = 0`) popups
///   at their exact screen coordinates so menus, dropdowns, and Save-As dialogs never disappear.
/// - Minimized windows are closed as native GPUI windows and returned in `minimized` so the
///   Coherence Bar can restore them with 1 click.
pub(crate) fn reconcile_projected_windows(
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
pub(crate) struct CoherenceFrameSnapshot {
    #[cfg(target_os = "windows")]
    pub(crate) surface: gpui::ID3D11Texture2D,
    #[cfg(target_os = "macos")]
    pub(crate) surface: screencapturekit::cv::CVPixelBuffer,
    #[cfg(target_os = "linux")]
    pub(crate) surface: crate::platform::linux_video_layer::LinuxVideoSurface,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl CoherenceFrameSnapshot {
    pub(crate) fn from_video_frame(frame: &VideoFrame) -> Self {
        Self {
            surface: frame.surface.clone(),
            width: frame.width,
            height: frame.height,
        }
    }
}

/// Shared state read by all open native [`crate::ui::coherence_window::CoherenceWindowView`] instances.
pub(crate) struct CoherenceSharedViewState {
    pub(crate) session_title: String,
    pub(crate) screen_width: u32,
    pub(crate) screen_height: u32,
    pub(crate) windows: HashMap<u64, CoherenceWindowDescriptor>,
    pub(crate) focused_window_id: Option<u64>,
    pub(crate) can_control: bool,
    pub(crate) host_os: RemoteHostOs,
    pub(crate) frame: Option<CoherenceFrameSnapshot>,
    pub(crate) suppress_host_bounds_until: HashMap<u64, Instant>,
    pub(crate) local_origins: HashMap<u64, (f32, f32)>,
    pub(crate) projection_scales: HashMap<u64, f32>,
    pub(crate) host_deltas: HashMap<u64, (i32, i32)>,
}

impl CoherenceSharedViewState {
    pub(crate) fn new(session_title: String, can_control: bool, host_os: RemoteHostOs) -> Self {
        Self {
            session_title,
            screen_width: 1920,
            screen_height: 1080,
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
        assert!(client.apply_snapshot(1, 1920, 1080, vec![w1.clone()]));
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
        assert!(client.apply_snapshot(2, 1920, 1080, vec![w1]));
        let guard = client.shared.lock().unwrap_or_else(|e| e.into_inner());
        let stored = guard.windows.get(&10).unwrap();
        assert_eq!(stored.bounds.x, 240);
        assert_eq!(stored.bounds.y, 180);
        assert_eq!(stored.bounds.width, 1024);
        assert_eq!(guard.host_deltas.get(&10), Some(&(140, 100)));
    }
}
