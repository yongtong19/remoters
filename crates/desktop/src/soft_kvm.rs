//! Zero-Video Soft KVM Engine:
//! - Persistent `KvmTopology` storage (`kvm_topology.json`).
//! - Pure, testable `EdgeCrossingController` state machine with hysteresis dead-zone,
//!   velocity/dwell guard, exact cross-resolution normalized coordinate mapping,
//!   edge-lock hotkey (`Ctrl+Alt+L` / `⌘⇧L`), and fullscreen-app guard.
//! - Zero-cost `SoftKvmRuntime`: when disabled (default), spawns 0 background hooks,
//!   0 timers, and 0 network connections.

use std::{
    collections::HashMap,
    fs,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use remoters_core::{
    Input, Point,
    kvm::{KvmControlMessage, KvmPeerEdgeConfig, KvmTopology, ScreenEdge},
    network::Pairing,
    session::{
        ClipboardData, FileTransferPurpose, StreamPreference, ViewerConnectOptions, ViewerSession,
    },
};

const KVM_TOPOLOGY_FILENAME: &str = "kvm_topology.json";

/// Returns the default path to `kvm_topology.json` inside the app config directory.
pub fn kvm_topology_path() -> Option<PathBuf> {
    crate::i18n::app_config_dir().map(|dir| dir.join(KVM_TOPOLOGY_FILENAME))
}

pub fn load_topology_from_path(path: &Path) -> KvmTopology {
    let Ok(raw) = fs::read_to_string(path) else {
        return KvmTopology::default();
    };
    let Ok(topology) = serde_json::from_str::<KvmTopology>(&raw) else {
        return KvmTopology::default();
    };
    if topology.validate().is_ok() {
        topology
    } else {
        KvmTopology::default()
    }
}

pub fn save_topology_to_path(path: &Path, topology: &KvmTopology) -> Result<()> {
    topology.validate()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(topology).context("Failed to serialize KVM topology.")?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

pub fn load_topology() -> KvmTopology {
    kvm_topology_path()
        .as_deref()
        .map(load_topology_from_path)
        .unwrap_or_default()
}

pub fn save_topology(topology: &KvmTopology) -> Result<()> {
    let Some(path) = kvm_topology_path() else {
        return Ok(());
    };
    save_topology_to_path(&path, topology)
}

/// Rectangular virtual screen bounds in desktop coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl ScreenBounds {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// Computes the `0.0..=1.0` ratio along the crossed edge (Y ratio for Left/Right,
    /// X ratio for Top/Bottom) so mismatched resolutions map seamlessly across edges.
    pub fn normalized_along_edge(self, edge: ScreenEdge, cursor_x: f32, cursor_y: f32) -> f32 {
        let ratio = if edge.is_horizontal() {
            if self.height > 1.0 {
                (cursor_y - self.y) / self.height
            } else {
                0.5
            }
        } else if self.width > 1.0 {
            (cursor_x - self.x) / self.width
        } else {
            0.5
        };
        if ratio.is_finite() {
            ratio.clamp(0.0, 1.0)
        } else {
            0.5
        }
    }

    /// Computes the exact pixel entry coordinates inside `self` when entering through
    /// `entry_edge` at `normalized_pos`, inset by `inset_px` to avoid boundary bounce.
    pub fn entry_point(
        self,
        entry_edge: ScreenEdge,
        normalized_pos: f32,
        inset_px: f32,
    ) -> (f32, f32) {
        let pos = if normalized_pos.is_finite() {
            normalized_pos.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let inset_x = inset_px.min((self.width * 0.25).max(1.0));
        let inset_y = inset_px.min((self.height * 0.25).max(1.0));
        match entry_edge {
            ScreenEdge::Left => (self.x + inset_x, self.y + pos * self.height),
            ScreenEdge::Right => (self.right() - inset_x, self.y + pos * self.height),
            ScreenEdge::Top => (self.x + pos * self.width, self.y + inset_y),
            ScreenEdge::Bottom => (self.x + pos * self.width, self.bottom() - inset_y),
        }
    }
}

/// Converts a normalized entry `(entry_edge, normalized_pos)` into wire `Point` (`0..=65535`).
pub fn normalized_entry_point_for_edge(entry_edge: ScreenEdge, normalized_pos: f32) -> Point {
    let pos = if normalized_pos.is_finite() {
        normalized_pos.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let (nx, ny) = match entry_edge {
        ScreenEdge::Left => (0.005, pos),
        ScreenEdge::Right => (0.995, pos),
        ScreenEdge::Top => (pos, 0.005),
        ScreenEdge::Bottom => (pos, 0.995),
    };
    Point {
        x: (nx * 65535.0).round() as u16,
        y: (ny * 65535.0).round() as u16,
    }
}

/// Tuning parameters for edge-crossing hysteresis and dwell/velocity guards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeCrossingTuning {
    /// Distance in pixels from screen edge considered "touching" the boundary.
    pub edge_margin_px: f32,
    /// Dead-zone inset applied upon entering/returning so slight jitter cannot bounce back.
    pub hysteresis_deadzone_px: f32,
    /// Continuous boundary dwell time required for low-velocity edge pushes.
    pub dwell: Duration,
    /// Instantaneous speed (px/sec) toward an edge that bypasses dwell for snappy flicks.
    pub fast_push_velocity_px_per_sec: f32,
    /// Cooldown window after any crossing during which opposite re-entry is suppressed.
    pub reentry_cooldown: Duration,
}

impl Default for EdgeCrossingTuning {
    fn default() -> Self {
        Self {
            edge_margin_px: 2.0,
            hysteresis_deadzone_px: 18.0,
            dwell: Duration::from_millis(45),
            fast_push_velocity_px_per_sec: 900.0,
            reentry_cooldown: Duration::from_millis(140),
        }
    }
}

/// Current Soft KVM input routing focus.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum KvmFocusState {
    #[default]
    Local,
    Remote {
        peer_id: String,
        peer_label: String,
        exit_edge: ScreenEdge,
        entry_edge: ScreenEdge,
    },
}

/// High-level transition emitted by [`EdgeCrossingController`].
#[derive(Clone, Debug, PartialEq)]
pub enum EdgeCrossingAction {
    None,
    EnterRemote {
        peer_id: String,
        peer_label: String,
        peer_address: String,
        exit_edge: ScreenEdge,
        entry_edge: ScreenEdge,
        normalized_pos: f32,
        initial_remote_point: Point,
    },
    ReturnLocal {
        peer_id: String,
        exit_edge: ScreenEdge,
        entry_edge: ScreenEdge,
        normalized_pos: f32,
        local_entry_point: (f32, f32),
    },
}

#[derive(Clone, Copy, Debug)]
struct EdgeDwell {
    edge: ScreenEdge,
    started_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct CursorSample {
    x: f32,
    y: f32,
    at: Instant,
}

/// Pure, deterministic Soft KVM edge-crossing state machine.
#[derive(Debug)]
pub struct EdgeCrossingController {
    tuning: EdgeCrossingTuning,
    focus: KvmFocusState,
    last_transition_at: Option<Instant>,
    dwell: Option<EdgeDwell>,
    last_local_sample: Option<CursorSample>,
    /// Virtual remote cursor tracked in normalized `[0.0, 1.0]` coordinates while `Remote`.
    remote_norm_x: f32,
    remote_norm_y: f32,
    /// Accumulated overshoot past the return boundary in normalized units.
    remote_return_overshoot: f32,
}

impl Default for EdgeCrossingController {
    fn default() -> Self {
        Self::new(EdgeCrossingTuning::default())
    }
}

impl EdgeCrossingController {
    pub fn new(tuning: EdgeCrossingTuning) -> Self {
        Self {
            tuning,
            focus: KvmFocusState::Local,
            last_transition_at: None,
            dwell: None,
            last_local_sample: None,
            remote_norm_x: 0.5,
            remote_norm_y: 0.5,
            remote_return_overshoot: 0.0,
        }
    }

    #[allow(dead_code)]
    pub fn focus(&self) -> &KvmFocusState {
        &self.focus
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.focus, KvmFocusState::Remote { .. })
    }

    /// Evaluates a local OS cursor observation against `topology`, respecting edge-lock,
    /// fullscreen-app guard, hysteresis cooldown, and velocity/dwell thresholds.
    pub fn observe_local_cursor(
        &mut self,
        cursor_x: f32,
        cursor_y: f32,
        local_bounds: ScreenBounds,
        topology: &KvmTopology,
        fullscreen_app_active: bool,
        now: Instant,
    ) -> EdgeCrossingAction {
        let prev = self.last_local_sample.replace(CursorSample {
            x: cursor_x,
            y: cursor_y,
            at: now,
        });

        if self.is_remote()
            || topology.edge_lock_enabled
            || (topology.fullscreen_guard && fullscreen_app_active)
        {
            self.dwell = None;
            return EdgeCrossingAction::None;
        }

        if let Some(last_at) = self.last_transition_at
            && now.saturating_duration_since(last_at) < self.tuning.reentry_cooldown
        {
            self.dwell = None;
            return EdgeCrossingAction::None;
        }

        let Some(hit_edge) = self.detect_edge(cursor_x, cursor_y, local_bounds) else {
            self.dwell = None;
            return EdgeCrossingAction::None;
        };

        let Some(peer) = topology.peer_for_edge(hit_edge) else {
            self.dwell = None;
            return EdgeCrossingAction::None;
        };

        // Check fast flick velocity toward `hit_edge` for responsive intentional crossing.
        let fast_push = prev.is_some_and(|sample| {
            let dt = now.saturating_duration_since(sample.at).as_secs_f32();
            if dt <= 0.0005 || dt > 0.25 {
                return false;
            }
            let inward_delta = match hit_edge {
                ScreenEdge::Left => sample.x - cursor_x,
                ScreenEdge::Right => cursor_x - sample.x,
                ScreenEdge::Top => sample.y - cursor_y,
                ScreenEdge::Bottom => cursor_y - sample.y,
            };
            (inward_delta / dt) >= self.tuning.fast_push_velocity_px_per_sec
        });

        let dwell_met = match self.dwell {
            Some(dwell) if dwell.edge == hit_edge => {
                now.saturating_duration_since(dwell.started_at) >= self.tuning.dwell
            }
            _ => {
                self.dwell = Some(EdgeDwell {
                    edge: hit_edge,
                    started_at: now,
                });
                self.tuning.dwell.is_zero()
            }
        };

        if !fast_push && !dwell_met {
            return EdgeCrossingAction::None;
        }

        let normalized_pos = local_bounds.normalized_along_edge(hit_edge, cursor_x, cursor_y);
        let entry_edge = hit_edge.opposite();
        let initial_remote_point = normalized_entry_point_for_edge(entry_edge, normalized_pos);
        self.remote_norm_x = f32::from(initial_remote_point.x) / 65535.0;
        self.remote_norm_y = f32::from(initial_remote_point.y) / 65535.0;
        self.remote_return_overshoot = 0.0;
        self.dwell = None;
        self.last_transition_at = Some(now);
        self.focus = KvmFocusState::Remote {
            peer_id: peer.peer_id.clone(),
            peer_label: peer.peer_label.clone(),
            exit_edge: hit_edge,
            entry_edge,
        };

        EdgeCrossingAction::EnterRemote {
            peer_id: peer.peer_id.clone(),
            peer_label: peer.peer_label.clone(),
            peer_address: peer.peer_address.clone(),
            exit_edge: hit_edge,
            entry_edge,
            normalized_pos,
            initial_remote_point,
        }
    }

    /// Processes relative mouse movement `(dx, dy)` while focused on a remote Soft KVM peer.
    /// Returns the normalized remote `Point` to forward, plus `ReturnLocal` if the cursor
    /// slides smoothly back across the opposite boundary edge.
    #[allow(dead_code)]
    pub fn apply_remote_delta(
        &mut self,
        dx: f32,
        dy: f32,
        remote_reference_size: (f32, f32),
        local_bounds: ScreenBounds,
        now: Instant,
    ) -> (Option<Point>, EdgeCrossingAction) {
        let KvmFocusState::Remote {
            peer_id,
            exit_edge,
            entry_edge,
            ..
        } = self.focus.clone()
        else {
            return (None, EdgeCrossingAction::None);
        };

        let ref_w = remote_reference_size.0.max(320.0);
        let ref_h = remote_reference_size.1.max(240.0);
        let raw_x = self.remote_norm_x + (dx / ref_w);
        let raw_y = self.remote_norm_y + (dy / ref_h);

        let cooldown_passed = self
            .last_transition_at
            .is_none_or(|at| now.saturating_duration_since(at) >= self.tuning.reentry_cooldown);
        let deadzone_norm = if entry_edge.is_horizontal() {
            (self.tuning.hysteresis_deadzone_px / ref_w).clamp(0.002, 0.05)
        } else {
            (self.tuning.hysteresis_deadzone_px / ref_h).clamp(0.002, 0.05)
        };

        let overshoot = match entry_edge {
            ScreenEdge::Left if raw_x < 0.0 => -raw_x,
            ScreenEdge::Right if raw_x > 1.0 => raw_x - 1.0,
            ScreenEdge::Top if raw_y < 0.0 => -raw_y,
            ScreenEdge::Bottom if raw_y > 1.0 => raw_y - 1.0,
            _ => 0.0,
        };

        if overshoot > 0.0 && cooldown_passed {
            self.remote_return_overshoot += overshoot;
            if self.remote_return_overshoot >= deadzone_norm {
                let normalized_pos = if entry_edge.is_horizontal() {
                    raw_y.clamp(0.0, 1.0)
                } else {
                    raw_x.clamp(0.0, 1.0)
                };
                let local_entry_point = local_bounds.entry_point(
                    exit_edge,
                    normalized_pos,
                    self.tuning.hysteresis_deadzone_px,
                );
                self.focus = KvmFocusState::Local;
                self.last_transition_at = Some(now);
                self.remote_return_overshoot = 0.0;
                self.dwell = None;
                return (
                    None,
                    EdgeCrossingAction::ReturnLocal {
                        peer_id,
                        exit_edge: entry_edge,
                        entry_edge: exit_edge,
                        normalized_pos,
                        local_entry_point,
                    },
                );
            }
        } else {
            self.remote_return_overshoot = 0.0;
        }

        self.remote_norm_x = raw_x.clamp(0.0, 1.0);
        self.remote_norm_y = raw_y.clamp(0.0, 1.0);
        let pt = Point {
            x: (self.remote_norm_x * 65535.0).round() as u16,
            y: (self.remote_norm_y * 65535.0).round() as u16,
        };
        (Some(pt), EdgeCrossingAction::None)
    }

    /// Forces focus back to `Local` immediately (used on Edge Lock hotkey, Escape,
    /// Soft KVM disable, or remote peer disconnect).
    pub fn force_return_local(
        &mut self,
        local_bounds: ScreenBounds,
        now: Instant,
    ) -> EdgeCrossingAction {
        let KvmFocusState::Remote {
            peer_id,
            exit_edge,
            entry_edge,
            ..
        } = std::mem::take(&mut self.focus)
        else {
            return EdgeCrossingAction::None;
        };
        let normalized_pos = if entry_edge.is_horizontal() {
            self.remote_norm_y.clamp(0.0, 1.0)
        } else {
            self.remote_norm_x.clamp(0.0, 1.0)
        };
        let local_entry_point = local_bounds.entry_point(
            exit_edge,
            normalized_pos,
            self.tuning.hysteresis_deadzone_px,
        );
        self.last_transition_at = Some(now);
        self.remote_return_overshoot = 0.0;
        self.dwell = None;
        EdgeCrossingAction::ReturnLocal {
            peer_id,
            exit_edge: entry_edge,
            entry_edge: exit_edge,
            normalized_pos,
            local_entry_point,
        }
    }

    /// Toggles `topology.edge_lock_enabled` and immediately returns focus to `Local`
    /// if locked while controlling a remote peer.
    #[allow(dead_code)]
    pub fn toggle_edge_lock(
        &mut self,
        topology: &mut KvmTopology,
        local_bounds: ScreenBounds,
        now: Instant,
    ) -> (bool, EdgeCrossingAction) {
        topology.edge_lock_enabled = !topology.edge_lock_enabled;
        let action = if topology.edge_lock_enabled {
            self.force_return_local(local_bounds, now)
        } else {
            EdgeCrossingAction::None
        };
        (topology.edge_lock_enabled, action)
    }

    fn detect_edge(&self, x: f32, y: f32, bounds: ScreenBounds) -> Option<ScreenEdge> {
        let m = self.tuning.edge_margin_px.max(0.0);
        if x <= bounds.x + m {
            Some(ScreenEdge::Left)
        } else if x >= bounds.right() - m - 1.0 {
            Some(ScreenEdge::Right)
        } else if y <= bounds.y + m {
            Some(ScreenEdge::Top)
        } else if y >= bounds.bottom() - m - 1.0 {
            Some(ScreenEdge::Bottom)
        } else {
            None
        }
    }
}

/// Peer connection credential entry provided to [`SoftKvmRuntime`] for enabled edges.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KvmPeerEndpoint {
    pub config: KvmPeerEdgeConfig,
    pub address: SocketAddrV4,
    pub pairing_code: String,
}

/// Commands dispatched to the background Soft KVM worker (only when enabled).
#[derive(Debug)]
enum KvmRuntimeCommand {
    UpdateTopology {
        topology: KvmTopology,
        endpoints: Vec<KvmPeerEndpoint>,
    },
    ForwardInput {
        peer_id: String,
        input: Input,
    },
    SyncClipboard {
        peer_id: String,
        data: ClipboardData,
    },
    DropFiles {
        peer_id: String,
        files: Vec<(String, PathBuf)>,
        point: Option<(f32, f32)>,
    },
    ReturnLocal,
    Shutdown,
}

/// Live status snapshot exposed to the desktop UI (read without blocking).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SoftKvmStatus {
    pub enabled: bool,
    pub active_focus: KvmFocusState,
    pub connected_peers: Vec<String>,
    pub last_error: Option<String>,
}

/// Zero-cost Soft KVM runtime manager.
///
/// **Zero-cost invariant**: when `enabled == false` (the default), `worker` is `None`:
/// zero OS cursor hooks, zero timers, zero background threads, and zero QUIC connections
/// are created or held.
pub struct SoftKvmRuntime {
    enabled: bool,
    status: Arc<Mutex<SoftKvmStatus>>,
    cmd_tx: Option<mpsc::Sender<KvmRuntimeCommand>>,
    stop_flag: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
}

impl Default for SoftKvmRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftKvmRuntime {
    /// Creates a disabled Soft KVM runtime with zero allocated threads/hooks/sockets.
    pub fn new() -> Self {
        Self {
            enabled: false,
            status: Arc::new(Mutex::new(SoftKvmStatus::default())),
            cmd_tx: None,
            stop_flag: None,
            worker: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns `true` only if a background worker thread is currently spawned.
    #[allow(dead_code)]
    pub fn has_background_worker(&self) -> bool {
        self.worker.is_some()
    }

    pub fn status(&self) -> SoftKvmStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Enables or disables Soft KVM. Disabling tears down every background worker and
    /// `input_only` QUIC session immediately, restoring zero idle overhead.
    pub fn set_enabled(
        &mut self,
        enabled: bool,
        topology: KvmTopology,
        endpoints: Vec<KvmPeerEndpoint>,
    ) {
        if !enabled {
            self.shutdown_worker();
            self.enabled = false;
            let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            *st = SoftKvmStatus::default();
            return;
        }

        self.enabled = true;
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::UpdateTopology {
                topology,
                endpoints,
            });
            return;
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let status = Arc::clone(&self.status);
        {
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.enabled = true;
            st.last_error = None;
        }
        let worker_stop = Arc::clone(&stop_flag);
        let worker = thread::Builder::new()
            .name("soft-kvm".into())
            .spawn(move || {
                run_soft_kvm_worker(topology, endpoints, cmd_rx, worker_stop, status);
            })
            .ok();

        if worker.is_some() {
            self.cmd_tx = Some(cmd_tx);
            self.stop_flag = Some(stop_flag);
            self.worker = worker;
        } else {
            self.enabled = false;
            let mut st = self.status.lock().unwrap_or_else(|e| e.into_inner());
            st.enabled = false;
            st.last_error = Some("Failed to start Soft KVM background worker.".to_owned());
        }
    }

    pub fn update_topology(&self, topology: KvmTopology, endpoints: Vec<KvmPeerEndpoint>) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::UpdateTopology {
                topology,
                endpoints,
            });
        }
    }

    #[allow(dead_code)]
    pub fn forward_input(&self, peer_id: String, input: Input) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::ForwardInput { peer_id, input });
        }
    }

    #[allow(dead_code)]
    pub fn sync_clipboard(&self, peer_id: String, data: ClipboardData) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::SyncClipboard { peer_id, data });
        }
    }

    #[allow(dead_code)]
    pub fn drop_files(
        &self,
        peer_id: String,
        files: Vec<(String, PathBuf)>,
        point: Option<(f32, f32)>,
    ) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::DropFiles {
                peer_id,
                files,
                point,
            });
        }
    }

    pub fn force_return_local(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(KvmRuntimeCommand::ReturnLocal);
        }
    }

    fn shutdown_worker(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::Release);
        }
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(KvmRuntimeCommand::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SoftKvmRuntime {
    fn drop(&mut self) {
        self.shutdown_worker();
    }
}

fn run_soft_kvm_worker(
    mut topology: KvmTopology,
    mut endpoints: Vec<KvmPeerEndpoint>,
    cmd_rx: mpsc::Receiver<KvmRuntimeCommand>,
    stop_flag: Arc<AtomicBool>,
    status: Arc<Mutex<SoftKvmStatus>>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };

    runtime.block_on(async move {
        let mut controller = EdgeCrossingController::default();
        let mut sessions: HashMap<String, ViewerSession> = HashMap::new();
        let mut poll = tokio::time::interval(Duration::from_millis(16));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        while !stop_flag.load(Ordering::Acquire) {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    KvmRuntimeCommand::Shutdown => {
                        for (_, session) in sessions.drain() {
                            session.disconnect().await;
                        }
                        return;
                    }
                    KvmRuntimeCommand::UpdateTopology {
                        topology: next_topo,
                        endpoints: next_eps,
                    } => {
                        topology = next_topo;
                        endpoints = next_eps;
                        // Drop sessions for peers no longer enabled in topology.
                        let enabled_ids: std::collections::HashSet<String> = topology
                            .edges
                            .iter()
                            .filter(|e| e.enabled)
                            .map(|e| e.peer_id.clone())
                            .collect();
                        let stale: Vec<String> = sessions
                            .keys()
                            .filter(|id| !enabled_ids.contains(*id))
                            .cloned()
                            .collect();
                        for id in stale {
                            if let Some(session) = sessions.remove(&id) {
                                session.disconnect().await;
                            }
                        }
                        if topology.edge_lock_enabled && controller.is_remote() {
                            let bounds = local_primary_bounds();
                            let action = controller.force_return_local(bounds, Instant::now());
                            apply_kvm_action(action, &mut sessions, &endpoints, &status).await;
                        }
                    }
                    KvmRuntimeCommand::ForwardInput { peer_id, input } => {
                        if let Some(session) = sessions.get_mut(&peer_id)
                            && session.input(input).await.is_err()
                        {
                            sessions.remove(&peer_id);
                        }
                    }
                    KvmRuntimeCommand::SyncClipboard { peer_id, data } => {
                        if let Some(session) = sessions.get(&peer_id) {
                            let _ = session.aux_sender().send_clipboard(&data).await;
                        }
                    }
                    KvmRuntimeCommand::DropFiles {
                        peer_id,
                        files,
                        point,
                    } => {
                        if let Some(session) = sessions.get(&peer_id)
                            && !files.is_empty()
                        {
                            let aux = session.aux_sender();
                            let _ = aux
                                .send_file_batch(
                                    FileTransferPurpose::Drop { point },
                                    &files,
                                    |_, _, _, _| {},
                                )
                                .await;
                        }
                    }
                    KvmRuntimeCommand::ReturnLocal => {
                        let bounds = local_primary_bounds();
                        let action = controller.force_return_local(bounds, Instant::now());
                        apply_kvm_action(action, &mut sessions, &endpoints, &status).await;
                    }
                }
            }

            poll.tick().await;
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            if !topology.has_enabled_peers() {
                continue;
            }
            if let Some((cx, cy)) = current_os_cursor_position() {
                let bounds = local_primary_bounds();
                let fullscreen = is_local_fullscreen_app_active(bounds);
                let action = controller.observe_local_cursor(
                    cx,
                    cy,
                    bounds,
                    &topology,
                    fullscreen,
                    Instant::now(),
                );
                if !matches!(action, EdgeCrossingAction::None) {
                    apply_kvm_action(action, &mut sessions, &endpoints, &status).await;
                }
            }
        }

        for (_, session) in sessions.drain() {
            session.disconnect().await;
        }
    });
}

async fn apply_kvm_action(
    action: EdgeCrossingAction,
    sessions: &mut HashMap<String, ViewerSession>,
    endpoints: &[KvmPeerEndpoint],
    status: &Arc<Mutex<SoftKvmStatus>>,
) {
    match action {
        EdgeCrossingAction::None => {}
        EdgeCrossingAction::EnterRemote {
            peer_id,
            peer_label,
            exit_edge,
            entry_edge,
            normalized_pos,
            initial_remote_point,
            ..
        } => {
            if !sessions.contains_key(&peer_id)
                && let Some(ep) = endpoints.iter().find(|e| e.config.peer_id == peer_id)
                && let Ok(pairing) = Pairing::parse(&ep.pairing_code)
            {
                match ViewerSession::connect_with_options(
                    ep.address,
                    pairing,
                    StreamPreference::input_only(),
                    ViewerConnectOptions { input_only: true },
                )
                .await
                {
                    Ok(session) => {
                        sessions.insert(peer_id.clone(), session);
                    }
                    Err(err) => {
                        let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
                        st.last_error = Some(format!("Soft KVM connect to {peer_label}: {err:#}"));
                        return;
                    }
                }
            }
            if let Some(session) = sessions.get_mut(&peer_id) {
                let _ = session
                    .send_kvm(&KvmControlMessage::EnterEdge {
                        entry_edge,
                        normalized_pos,
                    })
                    .await;
                let _ = session.input(Input::Move(initial_remote_point)).await;
            }
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.active_focus = KvmFocusState::Remote {
                peer_id,
                peer_label,
                exit_edge,
                entry_edge,
            };
            st.connected_peers = sessions.keys().cloned().collect();
            st.last_error = None;
        }
        EdgeCrossingAction::ReturnLocal {
            peer_id,
            exit_edge,
            normalized_pos,
            ..
        } => {
            if let Some(session) = sessions.get_mut(&peer_id) {
                let _ = session.input(Input::Release).await;
                let _ = session
                    .send_kvm(&KvmControlMessage::LeaveEdge {
                        exit_edge,
                        normalized_pos,
                    })
                    .await;
            }
            let mut st = status.lock().unwrap_or_else(|e| e.into_inner());
            st.active_focus = KvmFocusState::Local;
            st.connected_peers = sessions.keys().cloned().collect();
        }
    }
}

fn local_primary_bounds() -> ScreenBounds {
    if let Ok(monitor) = crate::platform::primary_monitor()
        && let (Ok(x), Ok(y), Ok(w), Ok(h)) =
            (monitor.x(), monitor.y(), monitor.width(), monitor.height())
        && w > 0
        && h > 0
    {
        return ScreenBounds::new(x as f32, y as f32, w as f32, h as f32);
    }
    ScreenBounds::new(0.0, 0.0, 1920.0, 1080.0)
}

#[cfg(target_os = "windows")]
fn current_os_cursor_position() -> Option<(f32, f32)> {
    #[repr(C)]
    struct WinPoint {
        x: i32,
        y: i32,
    }
    unsafe extern "system" {
        fn GetCursorPos(lp_point: *mut WinPoint) -> i32;
    }
    let mut pt = WinPoint { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } != 0 {
        Some((pt.x as f32, pt.y as f32))
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn current_os_cursor_position() -> Option<(f32, f32)> {
    crate::platform::macos_cg_input::current_cursor_location()
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn current_os_cursor_position() -> Option<(f32, f32)> {
    None
}

#[cfg(target_os = "windows")]
fn is_local_fullscreen_app_active(bounds: ScreenBounds) -> bool {
    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetDesktopWindow() -> isize;
        fn GetShellWindow() -> isize;
        fn GetWindowRect(hwnd: isize, lp_rect: *mut WinRect) -> i32;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 || hwnd == unsafe { GetDesktopWindow() } || hwnd == unsafe { GetShellWindow() } {
        return false;
    }
    let mut rect = WinRect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return false;
    }
    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    w >= bounds.width - 2.0 && h >= bounds.height - 2.0
}

#[cfg(not(target_os = "windows"))]
fn is_local_fullscreen_app_active(_bounds: ScreenBounds) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_topology() -> KvmTopology {
        let mut topo = KvmTopology::default();
        topo.set_edge(KvmPeerEdgeConfig {
            peer_id: "dev-mac".to_owned(),
            peer_label: "Studio Mac".to_owned(),
            peer_address: "198.51.100.14:47821".to_owned(),
            edge: ScreenEdge::Right,
            enabled: true,
        });
        topo.set_edge(KvmPeerEdgeConfig {
            peer_id: "dev-linux".to_owned(),
            peer_label: "Render Rig".to_owned(),
            peer_address: "198.51.100.28:47821".to_owned(),
            edge: ScreenEdge::Left,
            enabled: true,
        });
        topo
    }

    #[test]
    fn crossing_preserves_normalized_y_ratio_across_mismatched_resolutions() {
        let mut ctrl = EdgeCrossingController::default();
        let topo = sample_topology();
        let local_4k = ScreenBounds::new(0.0, 0.0, 3840.0, 2160.0);
        let t0 = Instant::now();

        // Grazing right edge briefly (10ms < 45ms dwell) must NOT trigger crossing.
        let a1 = ctrl.observe_local_cursor(3839.0, 540.0, local_4k, &topo, false, t0);
        assert_eq!(a1, EdgeCrossingAction::None);
        let a2 = ctrl.observe_local_cursor(
            3839.0,
            540.0,
            local_4k,
            &topo,
            false,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(a2, EdgeCrossingAction::None);

        // Holding at right edge past dwell (50ms) crosses into neighbor's Left edge at exact 25% Y!
        let a3 = ctrl.observe_local_cursor(
            3839.0,
            540.0,
            local_4k,
            &topo,
            false,
            t0 + Duration::from_millis(50),
        );
        match a3 {
            EdgeCrossingAction::EnterRemote {
                peer_id,
                exit_edge,
                entry_edge,
                normalized_pos,
                ..
            } => {
                assert_eq!(peer_id, "dev-mac");
                assert_eq!(exit_edge, ScreenEdge::Right);
                assert_eq!(entry_edge, ScreenEdge::Left);
                assert!((normalized_pos - 0.25).abs() < 1e-4);
            }
            other => panic!("expected EnterRemote, got {other:?}"),
        }
        assert!(ctrl.is_remote());

        // Pushing back past Left edge during reentry cooldown must NOT bounce back.
        let (_, early_back) = ctrl.apply_remote_delta(
            -40.0,
            0.0,
            (1920.0, 1080.0),
            local_4k,
            t0 + Duration::from_millis(90),
        );
        assert_eq!(early_back, EdgeCrossingAction::None);
        assert!(ctrl.is_remote());

        // Sliding smoothly back across Left edge after cooldown returns to Local at matching Y!
        let (_, back) = ctrl.apply_remote_delta(
            -60.0,
            270.0, // +25% Y on 1080p remote -> 0.50 Y total
            (1920.0, 1080.0),
            local_4k,
            t0 + Duration::from_millis(250),
        );
        match back {
            EdgeCrossingAction::ReturnLocal {
                peer_id,
                exit_edge,
                entry_edge,
                normalized_pos,
                local_entry_point,
            } => {
                assert_eq!(peer_id, "dev-mac");
                assert_eq!(exit_edge, ScreenEdge::Left);
                assert_eq!(entry_edge, ScreenEdge::Right);
                assert!((normalized_pos - 0.50).abs() < 1e-3);
                // Inset from right edge by hysteresis dead-zone to prevent bounce!
                assert!(local_entry_point.0 < local_4k.right() - 10.0);
                assert!((local_entry_point.1 - 1080.0).abs() < 5.0);
            }
            other => panic!("expected ReturnLocal, got {other:?}"),
        }
        assert!(!ctrl.is_remote());
    }

    #[test]
    fn fast_flick_crosses_immediately_while_edge_lock_and_fullscreen_guard_block() {
        let mut ctrl = EdgeCrossingController::default();
        let mut topo = sample_topology();
        let bounds = ScreenBounds::new(0.0, 0.0, 1920.0, 1080.0);
        let t0 = Instant::now();

        // Fullscreen app active blocks crossing when fullscreen_guard is true.
        assert_eq!(
            ctrl.observe_local_cursor(1880.0, 540.0, bounds, &topo, true, t0),
            EdgeCrossingAction::None
        );
        assert_eq!(
            ctrl.observe_local_cursor(
                1919.0,
                540.0,
                bounds,
                &topo,
                true,
                t0 + Duration::from_millis(16),
            ),
            EdgeCrossingAction::None
        );

        // Edge lock blocks crossing even when not fullscreen.
        topo.edge_lock_enabled = true;
        assert_eq!(
            ctrl.observe_local_cursor(
                1919.0,
                540.0,
                bounds,
                &topo,
                false,
                t0 + Duration::from_millis(120),
            ),
            EdgeCrossingAction::None
        );

        // Unlocking and doing a fast flick (~2500 px/s) crosses immediately!
        topo.edge_lock_enabled = false;
        ctrl.observe_local_cursor(
            1870.0,
            540.0,
            bounds,
            &topo,
            false,
            t0 + Duration::from_millis(200),
        );
        let flick = ctrl.observe_local_cursor(
            1919.0,
            540.0,
            bounds,
            &topo,
            false,
            t0 + Duration::from_millis(216),
        );
        assert!(matches!(flick, EdgeCrossingAction::EnterRemote { .. }));

        // Toggling edge lock while remote immediately forces return to Local!
        let (locked, return_action) =
            ctrl.toggle_edge_lock(&mut topo, bounds, t0 + Duration::from_millis(250));
        assert!(locked);
        assert!(matches!(
            return_action,
            EdgeCrossingAction::ReturnLocal { .. }
        ));
        assert!(!ctrl.is_remote());
    }

    #[test]
    fn topology_persistence_roundtrip() {
        let dir = std::env::temp_dir().join(format!("remoters-kvm-test-{}", std::process::id()));
        let path = dir.join(KVM_TOPOLOGY_FILENAME);
        let mut topo = sample_topology();
        topo.edge_lock_enabled = true;
        topo.fullscreen_guard = false;
        save_topology_to_path(&path, &topo).unwrap();
        let loaded = load_topology_from_path(&path);
        assert_eq!(loaded, topo);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn soft_kvm_runtime_is_zero_cost_when_disabled() {
        let mut runtime = SoftKvmRuntime::new();
        assert!(!runtime.is_enabled());
        assert!(!runtime.has_background_worker());
        assert_eq!(runtime.status().active_focus, KvmFocusState::Local);
        runtime.set_enabled(false, KvmTopology::default(), Vec::new());
        assert!(!runtime.has_background_worker());
    }
}
