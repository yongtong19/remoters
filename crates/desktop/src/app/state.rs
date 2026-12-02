use std::{
    cell::Cell,
    collections::HashSet,
    net::{SocketAddr, SocketAddrV4},
    rc::Rc,
    sync::{Arc, mpsc::Receiver},
    time::{Duration, Instant},
};

use gpui::{Bounds, Context, Entity, FocusHandle, Pixels, SharedString, Window, prelude::*};
use gpui_component::{
    IndexPath,
    input::{InputEvent, InputState},
    select::SelectState,
};
use remoters_core::{
    Button, DEFAULT_PORT, HostDisplayDescriptor, Point,
    network::{
        Pairing,
        discovery::{DiscoveredHost, DiscoveryBeacon, DiscoveryScanner},
    },
    session::{CodecPreference, CursorShape, DisplayPreference, StreamPreference},
};
use tokio::sync::Notify;

use crate::{
    account_ui::AccountState,
    i18n, metrics,
    platform::{
        self,
        display::{
            self, DisplayChoice, ResolutionChoice, ViewerResolution, ViewerResolutionChoice,
        },
    },
    sharing::{self, HostControlMode, HostEvent},
    viewer,
};

use super::{
    cli::StartupOptions,
    discovery::{local_addresses, local_interface_addresses},
};

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) enum Role {
    #[default]
    Connect,
    Share,
    KvmSidecar,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ActiveTab {
    #[default]
    Home,
    Session(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionTabStatus {
    Connecting,
    Reconnecting,
    Live,
    Closed,
}

pub(crate) const AUTO_RECONNECT_MAX_ATTEMPTS: u8 = 4;
pub(crate) const AUTO_RECONNECT_BACKOFF_SECS: [u64; 4] = [1, 2, 4, 8];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionReconnectState {
    pub(crate) attempt: u8,
    pub(crate) max_attempts: u8,
    pub(crate) next_retry_at: Option<Instant>,
    pub(crate) last_error: String,
    pub(crate) dialing: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct LargeClipboardPrompt {
    pub(crate) paths: Vec<std::path::PathBuf>,
    pub(crate) file_count: usize,
    pub(crate) total_bytes: u64,
    pub(crate) created_at: Instant,
}

pub(crate) struct Sharing {
    pub(crate) host: sharing::Host,
    pub(crate) events: Receiver<HostEvent>,
    pub(crate) peers: Vec<SocketAddr>,
    pub(crate) controller: Option<SocketAddr>,
    pub(crate) display_summary: String,
    pub(crate) active_format: Option<(u16, u16, u16)>,
    pub(crate) _display: Option<display::VirtualDisplay>,
    pub(crate) _beacon: Option<DiscoveryBeacon>,
}

pub(crate) struct ServiceIpcState {
    pub(crate) client: crate::host_service::HostServiceClient,
    pub(crate) snapshot: crate::host_service::HostServiceSnapshot,
}

pub(crate) struct ServicePollUpdate {
    pub(crate) platform_status: crate::host_service::ServicePlatformStatus,
    pub(crate) connected: Option<(
        crate::host_service::HostServiceClient,
        crate::host_service::HostServiceSnapshot,
    )>,
}

pub(crate) struct ServiceCommandOutcome {
    pub(crate) snapshot: Option<crate::host_service::HostServiceSnapshot>,
    pub(crate) notice: Option<(String, bool)>,
    pub(crate) refresh_after: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionReconnectParams {
    pub(crate) address: SocketAddrV4,
    pub(crate) pairing_code: String,
    pub(crate) title: String,
    pub(crate) codec_preference: CodecPreference,
    pub(crate) hdr_enabled: bool,
    pub(crate) resolution: ViewerResolution,
    pub(crate) fps_cap: Option<u16>,
    pub(crate) relay_fallback: Option<viewer::RelayFallbackContext>,
    pub(crate) remote_control_device_id: Option<String>,
}

#[derive(Clone)]
pub(crate) enum CustomCursorRender {
    Native {
        id: u64,
        source: remoters_core::session::CursorImage,
        registered_scale: f32,
        registered_dpi: f32,
    },
    Fallback {
        image: Arc<gpui::RenderImage>,
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
    },
}

impl CustomCursorRender {
    pub(crate) fn native_id(&self) -> Option<u64> {
        match self {
            Self::Native { id, .. } => Some(*id),
            Self::Fallback { .. } => None,
        }
    }

    pub(crate) fn is_fallback(&self) -> bool {
        matches!(self, Self::Fallback { .. })
    }
}

pub(crate) struct Viewer {
    pub(crate) connection: viewer::Connection,
    pub(crate) was_established: bool,
    pub(crate) can_control: bool,
    pub(crate) auto_control_armed: bool,
    pub(crate) paused_by_user: bool,
    pub(crate) blur_suspended: bool,
    pub(crate) frame: Option<platform::VideoFrame>,
    pub(crate) synthetic_backdrop: bool,
    pub(crate) frame_seq: u64,
    pub(crate) static_full_color_enabled: bool,
    pub(crate) static_overlay: crate::static_overlay::StaticOverlayState,
    pub(crate) remote_cursor: CursorShape,
    pub(crate) remote_cursor_image: Option<CustomCursorRender>,
    pub(crate) host_cursor_mode: bool,
    pub(crate) local_cursor_pos: Option<gpui::Point<gpui::Pixels>>,
    pub(crate) audio_muted: bool,
    pub(crate) mic_enabled: bool,
    pub(crate) remote_privacy_screen: bool,
    pub(crate) remote_privacy_busy: bool,
    pub(crate) remote_privacy_rx: Option<Receiver<Result<bool, String>>>,
    pub(crate) quality_expanded: bool,
    pub(crate) replay_expanded: bool,
    pub(crate) sessions_expanded: bool,
    pub(crate) displays_expanded: bool,
    pub(crate) host_displays: Vec<HostDisplayDescriptor>,
    pub(crate) active_display_id: Option<String>,
    pub(crate) resolution: ViewerResolution,
    pub(crate) fps_cap: Option<u16>,
    pub(crate) active_bitrate_mbps: Option<u16>,
    pub(crate) frame_pacing: viewer::FramePacingMode,
    pub(crate) telemetry: metrics::SessionTelemetry,
    pub(crate) transfer_notice: Option<(String, bool, bool, Instant)>,
    pub(crate) transfer_progress: Option<viewer::TransferProgress>,
    pub(crate) large_clipboard_prompt: Option<LargeClipboardPrompt>,
    pub(crate) controlling: bool,
    pub(crate) session_menu_open: bool,
    pub(crate) stats_section_open: bool,
    pub(crate) stats_hud_open: bool,
    pub(crate) menu_dock: Option<ControlDock>,
    pub(crate) menu_drag: Option<MenuDrag>,
    pub(crate) pill_hovered: bool,
    pub(crate) pill_active_at: Instant,
    pub(crate) pill_dimmed: bool,
    pub(crate) control_bar_hidden: bool,
    pub(crate) replay_preset: remoters_core::replay::ReplayDurationPreset,
    pub(crate) rewind: Option<crate::replay_dvr::RewindController>,
    pub(crate) replay_save_job: Option<crate::replay_dvr::ReplaySaveJob>,
    pub(crate) replay_saved_toast: Option<crate::replay_dvr::SavedClipToast>,
    pub(crate) replay_scrub_bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub(crate) coherence: Option<crate::coherence::CoherenceClientState>,
    pub(crate) sidecar: Option<crate::sidecar::SidecarSessionState>,
}

impl Viewer {
    pub(crate) fn collapse_menu_insets(&mut self) {
        self.sessions_expanded = false;
        self.displays_expanded = false;
        self.stats_section_open = false;
        self.quality_expanded = false;
        self.replay_expanded = false;
    }

    pub(crate) fn display_frame(&self) -> Option<&platform::VideoFrame> {
        self.rewind
            .as_ref()
            .and_then(|r| r.current_frame.as_ref())
            .or(self.frame.as_ref())
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(crate) fn display_frame_seq(&self) -> u64 {
        if let Some(rewind) = self.rewind.as_ref()
            && rewind.current_frame.is_some()
        {
            return rewind.frame_seq | (1u64 << 63);
        }
        self.frame_seq
    }
}

pub(crate) struct SessionTab {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) target_key: String,
    pub(crate) reconnect: SessionReconnectParams,
    pub(crate) viewer: Viewer,
    pub(crate) reconnecting: Option<SessionReconnectState>,
    pub(crate) closed_notice: Option<(String, bool)>,
}

impl SessionTab {
    pub(crate) fn status(&self) -> SessionTabStatus {
        if self.closed_notice.is_some() {
            SessionTabStatus::Closed
        } else if self.reconnecting.is_some() {
            SessionTabStatus::Reconnecting
        } else if self.viewer.frame.is_some() || self.viewer.synthetic_backdrop {
            SessionTabStatus::Live
        } else {
            SessionTabStatus::Connecting
        }
    }
}

pub(crate) fn apply_host_displays(
    host_displays: &mut Vec<HostDisplayDescriptor>,
    active_display_id: &mut Option<String>,
    incoming: Vec<HostDisplayDescriptor>,
    active_id: String,
) -> bool {
    let resolved_active = if incoming.is_empty() {
        None
    } else if incoming.iter().any(|d| d.id == active_id) {
        Some(active_id)
    } else {
        incoming
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| incoming.first())
            .map(|d| d.id.clone())
    };
    let changed = *host_displays != incoming || *active_display_id != resolved_active;
    if changed {
        *host_displays = incoming;
        *active_display_id = resolved_active;
    }
    changed
}

pub(crate) fn select_display_request(
    host_displays: &[HostDisplayDescriptor],
    active_display_id: Option<&str>,
    can_control: bool,
    target_id: &str,
) -> Option<String> {
    if !can_control {
        return None;
    }
    let target = target_id.trim();
    if target.is_empty() {
        return None;
    }
    if active_display_id == Some(target) {
        return None;
    }
    host_displays
        .iter()
        .find(|d| d.id == target)
        .map(|d| d.id.clone())
}

pub(crate) fn active_host_display<'a>(
    host_displays: &'a [HostDisplayDescriptor],
    active_display_id: Option<&str>,
) -> Option<&'a HostDisplayDescriptor> {
    active_display_id
        .and_then(|id| host_displays.iter().find(|d| d.id == id))
        .or_else(|| host_displays.iter().find(|d| d.is_primary))
        .or_else(|| host_displays.first())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ControlDock {
    pub(crate) right: bool,
    pub(crate) y: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct MenuDrag {
    pub(crate) pointer_start: (f32, f32),
    pub(crate) origin_start: (f32, f32),
    pub(crate) current_pos: (f32, f32),
    pub(crate) moved: bool,
}

pub(crate) struct Desktop {
    pub(crate) role: Role,
    pub(crate) address: Entity<InputState>,
    pub(crate) code: Entity<InputState>,
    pub(crate) local_ip: Entity<SelectState<Vec<SharedString>>>,
    pub(crate) display: Entity<SelectState<Vec<DisplayChoice>>>,
    pub(crate) virtual_resolution: Entity<SelectState<Vec<ResolutionChoice>>>,
    pub(crate) viewer_resolution: Entity<SelectState<Vec<ViewerResolutionChoice>>>,
    pub(crate) port: Entity<InputState>,
    pub(crate) view_only: bool,
    pub(crate) host_control_mode: HostControlMode,
    pub(crate) privacy_screen: bool,
    pub(crate) codec_preference: CodecPreference,
    pub hdr_enabled: bool,
    pub(crate) fps_cap: Option<u16>,
    pub(crate) bitrate_mbps: Option<u16>,
    pub(crate) frame_pacing: viewer::FramePacingMode,
    pub(crate) scanner: Option<DiscoveryScanner>,
    pub(crate) discovered: Vec<DiscoveredHost>,
    pub(crate) sharing: Option<Sharing>,
    pub(crate) sessions: Vec<SessionTab>,
    pub(crate) active_tab: ActiveTab,
    pub(crate) next_session_id: u64,
    pub(crate) remote_focus: FocusHandle,
    pub(crate) approval_focus: FocusHandle,
    pub(crate) screen_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) pressed_buttons: HashSet<Button>,
    pub(crate) modifiers: [bool; 4],
    pub(crate) platform_chord_keys: HashSet<u16>,
    pub(crate) last_sent_move: Option<Point>,
    pub(crate) last_clipboard_hash: Option<u64>,
    pub(crate) status: Option<(String, bool)>,
    pub(crate) reveal: bool,
    pub(crate) locale_menu_open: bool,
    pub(crate) advanced_options_open: bool,
    pub(crate) account: AccountState,
    pub(crate) update: super::updater::UpdateState,
    pub(crate) previews: crate::preview::PreviewStore,
    pub(crate) wake: Arc<Notify>,
    pub(crate) tray: Option<crate::tray::TrayHandle>,
    pub(crate) last_tray_snapshot: Option<crate::tray::TraySnapshot>,
    pub(crate) allow_quit: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) vsync_frame_scheduled: bool,
    pub(crate) service_status: crate::host_service::ServicePlatformStatus,
    pub(crate) service_busy: bool,
    pub(crate) service_action_rx:
        Option<std::sync::mpsc::Receiver<crate::host_service::ServiceActionResult>>,
    pub(crate) preferred_ipc_endpoint: Option<crate::host_service::IpcEndpoint>,
    pub(crate) service_ipc: Option<ServiceIpcState>,
    pub(crate) service_synced_config: Option<crate::host_service::ServiceConfig>,
    pub(crate) service_poll_in_flight: bool,
    pub(crate) service_poll_rx: Option<std::sync::mpsc::Receiver<ServicePollUpdate>>,
    pub(crate) service_cmd_busy: bool,
    pub(crate) service_cmd_rxs: Vec<std::sync::mpsc::Receiver<ServiceCommandOutcome>>,
    pub(crate) last_account_signed_in: bool,
    pub(crate) last_service_account_sync: Option<(String, Instant)>,
    pub(crate) local_approvals: Arc<crate::host_service::PendingApprovalRegistry>,
    pub(crate) local_control_sharing: Arc<std::sync::Mutex<crate::account::LocalSharingSnapshot>>,
    pub(crate) local_webrtc_offer_slot: sharing::SharedWebRtcOfferSlot,
    pub(crate) approval_seen_ids: HashSet<String>,
    pub(crate) approval_responding_ids: HashSet<String>,
    pub(crate) approval_last_countdown_sec: Option<u64>,
    pub(crate) sidecar_target_id: Option<String>,
    pub(crate) sidecar_placement: remoters_core::ScreenEdge,
    pub(crate) sidecar_resolution_mode: crate::sidecar::SidecarResolutionMode,
    pub(crate) kvm_topology: remoters_core::KvmTopology,
    pub(crate) kvm_selected_edge: Option<remoters_core::ScreenEdge>,
    pub(crate) soft_kvm: crate::soft_kvm::SoftKvmRuntime,
    pub(crate) share_qr_cache: Option<super::qr::ShareQrCache>,
    pub(crate) fixture_share_invite: Option<super::qr::FixtureShareInvite>,
    pub(crate) main_window_handle: Option<gpui::AnyWindowHandle>,
    #[cfg(target_os = "macos")]
    pub(crate) native_video_layer: Option<platform::macos_video_layer::MacosVideoLayer>,
    #[cfg(target_os = "windows")]
    pub(crate) native_video_layer: Option<platform::windows_video_layer::WindowsVideoLayer>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(crate) native_video_backdrop_transparent: bool,
    #[cfg(target_os = "windows")]
    pub(crate) native_video_visible: bool,
    #[cfg(target_os = "windows")]
    pub(crate) native_video_presented_key: Option<(u64, u64)>,
    #[cfg(target_os = "windows")]
    pub(crate) native_video_viewport_px: Option<(i32, i32, u32, u32)>,
}

struct DesktopHostControlHandler {
    sharing: Arc<std::sync::Mutex<crate::account::LocalSharingSnapshot>>,
    approvals: Arc<crate::host_service::PendingApprovalRegistry>,
    approval_timeout: Duration,
    webrtc_offer_slot: sharing::SharedWebRtcOfferSlot,
}

impl crate::account::HostControlHandler for DesktopHostControlHandler {
    fn current_snapshot(&self, device_id: &str) -> remoters_core::account::HostControlSnapshot {
        self.sharing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .to_control_snapshot(device_id)
    }

    fn execute_command(
        &self,
        device_id: &str,
        _request_id: &str,
        command: remoters_core::account::ServerToHostCommand,
    ) -> crate::account::HostCommandOutcome {
        match command {
            remoters_core::account::ServerToHostCommand::GetSnapshot => {
                crate::account::HostCommandOutcome::CommandResult {
                    ok: true,
                    message: None,
                    snapshot: Some(self.current_snapshot(device_id)),
                }
            }
            remoters_core::account::ServerToHostCommand::RequestApproval {
                request_id,
                viewer_label,
                permission,
                source_ip,
            } => self.approvals.wait_for_approval_blocking(
                request_id,
                viewer_label,
                permission,
                source_ip,
                self.approval_timeout,
            ),
            remoters_core::account::ServerToHostCommand::WebRtcOffer {
                offer_sdp,
                pairing_code,
                width,
                height,
                max_fps,
                codec,
                bitrate_mbps,
                view_only,
                ice_servers,
            } => {
                let req = remoters_core::session::webrtc::WebRtcOfferRequest {
                    code: pairing_code,
                    sdp: offer_sdp,
                    width,
                    height,
                    max_fps,
                    codec,
                    bitrate_mbps,
                    view_only,
                    ice_servers,
                    allow_public_peers: true,
                };
                let peer_addr =
                    SocketAddr::V4(SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0));
                match self.webrtc_offer_slot.submit_offer(req, peer_addr) {
                    Ok(resp) => crate::account::HostCommandOutcome::WebRtcAnswer(
                        remoters_core::account::HostWebRtcAnswer {
                            ok: true,
                            answer_sdp: Some(resp.sdp),
                            width: Some(u32::from(resp.format.width)),
                            height: Some(u32::from(resp.format.height)),
                            fps: Some(resp.format.fps),
                            codec: Some(resp.format.codec),
                            hdr: Some(resp.format.hdr),
                            can_control: Some(resp.can_control),
                            status_code: Some(200),
                            error: None,
                        },
                    ),
                    Err(err) => crate::account::HostCommandOutcome::WebRtcAnswer(
                        remoters_core::account::HostWebRtcAnswer {
                            ok: false,
                            status_code: Some(err.status),
                            error: Some(err.message),
                            ..Default::default()
                        },
                    ),
                }
            }
            _ => crate::account::HostCommandOutcome::CommandResult {
                ok: false,
                message: Some(
                    "Remote host control commands require the background host service.".to_owned(),
                ),
                snapshot: Some(self.current_snapshot(device_id)),
            },
        }
    }

    fn start_approval(
        &self,
        _device_id: &str,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
    ) -> Option<tokio::sync::oneshot::Receiver<crate::account::HostCommandOutcome>> {
        Some(self.approvals.start_approval_oneshot(
            request_id,
            viewer_label,
            permission,
            source_ip,
            self.approval_timeout,
        ))
    }
}

impl Desktop {
    pub(crate) fn new(
        window: &mut Window,
        startup: &StartupOptions,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::clipboard::cleanup_stale_staging();
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("192.168.1.20:47821"));
        let code = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(i18n::tr().pairing_code_placeholder)
                .masked(true)
        });
        let initial_port = startup.bind_port.unwrap_or(DEFAULT_PORT).to_string();
        let port = cx.new(|cx| InputState::new(window, cx).default_value(initial_port));
        let mut addresses = local_addresses();
        let ip_row = if let Some(bind_ip) = startup.bind_ip {
            let bind_text: SharedString = bind_ip.to_string().into();
            if let Some(pos) = addresses.iter().position(|ip| *ip == bind_text) {
                pos
            } else {
                addresses.insert(0, bind_text);
                0
            }
        } else {
            0
        };
        let local_ip = cx.new(|cx| {
            SelectState::new(
                addresses,
                Some(IndexPath::default().row(ip_row)),
                window,
                cx,
            )
        });

        let choices = display::display_choices();
        let display_row = startup
            .display
            .and_then(|target| choices.iter().position(|choice| choice.source == target))
            .unwrap_or(0);
        let display = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(IndexPath::default().row(display_row)),
                window,
                cx,
            )
        });
        let virtual_resolution = cx.new(|cx| {
            SelectState::new(
                display::virtual_resolution_choices(),
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
        let viewer_resolution = cx.new(|cx| {
            SelectState::new(
                display::viewer_resolution_choices(),
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
        let scanner = DiscoveryScanner::start(local_interface_addresses()).ok();
        let discovered = scanner
            .as_ref()
            .map(DiscoveryScanner::hosts)
            .unwrap_or_default();
        cx.observe_window_activation(window, |desktop, window, cx| {
            if !window.is_window_active() {
                if desktop.is_controlling() {
                    desktop.suspend_for_blur(window, cx);
                }
            } else {
                let mut restored = false;
                if let Some(tab) = desktop.active_session_mut()
                    && tab.closed_notice.is_none()
                    && tab.reconnecting.is_none()
                    && should_restore_control_on_focus(
                        tab.viewer.can_control,
                        tab.viewer.paused_by_user,
                        tab.viewer.blur_suspended,
                        tab.viewer.auto_control_armed,
                    )
                {
                    tab.viewer.controlling = true;
                    tab.viewer.blur_suspended = false;
                    tab.viewer.auto_control_armed = false;
                    restored = true;
                }
                if restored {
                    window.focus(&desktop.remote_focus);
                    cx.notify();
                }
                if desktop.sync_clipboard(cx) {
                    cx.notify();
                }
            }
            desktop.sync_window_input_mode(window);
        })
        .detach();
        let wake = Arc::new(Notify::new());
        let tray = crate::tray::TrayHandle::start(wake.clone());
        let allow_quit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let preferred_ipc_endpoint = startup
            .ipc_endpoint
            .as_deref()
            .and_then(|raw| crate::host_service::IpcEndpoint::parse(raw).ok());
        let service_status = super::session_lifecycle::query_platform_service_status();
        let service_ipc =
            super::session_lifecycle::probe_ipc_service(preferred_ipc_endpoint.as_ref())
                .map(|(client, snapshot)| ServiceIpcState { client, snapshot });
        let suppress_idle_heartbeat =
            resolve_suppress_idle_heartbeat(service_ipc.is_some(), service_status);
        let approval_wake = wake.clone();
        let local_approvals = Arc::new(crate::host_service::PendingApprovalRegistry::new(Some(
            Arc::new(move || {
                approval_wake.notify_one();
            }),
        )));
        let local_control_sharing = Arc::new(std::sync::Mutex::new(
            crate::account::LocalSharingSnapshot {
                suppress_heartbeat: suppress_idle_heartbeat,
                service_mode: Some("desktop".to_owned()),
                ..Default::default()
            },
        ));
        let local_webrtc_offer_slot = sharing::SharedWebRtcOfferSlot::new();
        let control_handler: Arc<dyn crate::account::HostControlHandler> =
            Arc::new(DesktopHostControlHandler {
                sharing: local_control_sharing.clone(),
                approvals: local_approvals.clone(),
                approval_timeout: crate::host_service::DEFAULT_HOST_APPROVAL_TIMEOUT,
                webrtc_offer_slot: local_webrtc_offer_slot.clone(),
            });
        let account = AccountState::new(
            window,
            startup.account_server.clone(),
            suppress_idle_heartbeat,
            wake.clone(),
            Some(control_handler),
            cx,
        );
        let last_account_signed_in = account.user.is_some();
        let ui_wake = wake.clone();
        cx.spawn_in(window, async move |handle, cx| {
            loop {
                ui_wake.notified().await;
                let Ok(()) = handle.update_in(cx, |desktop, window, cx| {
                    desktop.poll(window, cx);
                }) else {
                    break;
                };
            }
        })
        .detach();
        let tick_wake = wake.clone();
        cx.spawn_in(window, async move |handle, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                ticks = ticks.wrapping_add(1);
                let Ok(changed) = handle.update_in(cx, |desktop, window, cx| {
                    let mut changed = false;
                    if desktop.sync_clipboard(cx) {
                        changed = true;
                    }
                    if desktop.process_due_reconnects(window, cx) {
                        changed = true;
                    }
                    if desktop.update.poll() {
                        changed = true;
                    }
                    for tab in &mut desktop.sessions {
                        if let Some((_, _, active, updated_at)) = &tab.viewer.transfer_notice
                            && !*active
                            && updated_at.elapsed() >= Duration::from_secs(4)
                        {
                            tab.viewer.transfer_notice = None;
                            if desktop.active_tab == ActiveTab::Session(tab.id) {
                                changed = true;
                            }
                        }
                        if let Some(prompt) = &tab.viewer.large_clipboard_prompt
                            && prompt.created_at.elapsed() >= Duration::from_secs(30)
                        {
                            tab.viewer.large_clipboard_prompt = None;
                            if desktop.active_tab == ActiveTab::Session(tab.id) {
                                changed = true;
                            }
                        }
                    }
                    if let Some(tab) = desktop.active_session_mut() {
                        if tab.closed_notice.is_none()
                            && !tab.viewer.control_bar_hidden
                            && !tab.viewer.session_menu_open
                            && !tab.viewer.pill_hovered
                            && tab.viewer.menu_drag.is_none()
                            && !tab.viewer.pill_dimmed
                            && tab.viewer.pill_active_at.elapsed() >= Duration::from_millis(2500)
                        {
                            tab.viewer.pill_dimmed = true;
                            changed = true;
                        }
                        if ticks.is_multiple_of(3)
                            && (tab.viewer.session_menu_open || tab.viewer.stats_hud_open)
                        {
                            tab.viewer.telemetry = tab.viewer.connection.telemetry();
                            changed = true;
                        }
                    }
                    if ticks.is_multiple_of(3)
                        && desktop.active_tab == ActiveTab::Home
                        && desktop.sync_discovered()
                    {
                        changed = true;
                    }
                    let poll_stride = if desktop.service_ipc.is_some()
                        && (desktop.is_sharing_active() || desktop.has_pending_approvals())
                    {
                        2
                    } else if desktop.active_tab == ActiveTab::Home && desktop.role == Role::Share {
                        4
                    } else {
                        8
                    };
                    if ticks.is_multiple_of(poll_stride) {
                        desktop.trigger_service_poll();
                    }
                    let next_countdown = desktop
                        .active_pending_approval()
                        .map(|req| req.remaining_secs_at(crate::host_service::unix_now_ms()));
                    if next_countdown != desktop.approval_last_countdown_sec {
                        desktop.approval_last_countdown_sec = next_countdown;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                    changed
                }) else {
                    break;
                };
                if changed {
                    tick_wake.notify_one();
                }
            }
        })
        .detach();

        #[cfg(target_os = "macos")]
        let native_video_layer = if platform::macos_video_layer::env_enabled() {
            match platform::macos_video_layer::MacosVideoLayer::attach_to_current_window() {
                Ok(layer) => {
                    crate::debug::record_event(
                        "native_video_layer",
                        "attached macOS AVSampleBufferDisplayLayer behind GPUI CAMetalLayer",
                    );
                    Some(layer)
                }
                Err(err) => {
                    crate::debug::record_event(
                        "native_video_layer",
                        format!("unavailable, falling back to gpui::surface: {err:#}"),
                    );
                    None
                }
            }
        } else {
            crate::debug::record_event(
                "native_video_layer",
                "disabled via REMOTERS_NATIVE_VIDEO_LAYER=0; using gpui::surface",
            );
            None
        };
        #[cfg(target_os = "windows")]
        let native_video_layer = if platform::windows_video_layer::env_enabled() {
            let attach_result =
                (|| -> anyhow::Result<platform::windows_video_layer::WindowsVideoLayer> {
                    let hwnd = extract_win32_hwnd(window)?;
                    let device = window.d3d11_device().ok_or_else(|| {
                        anyhow::anyhow!("GPUI window did not expose an ID3D11Device")
                    })?;
                    platform::windows_video_layer::WindowsVideoLayer::attach(hwnd, &device)
                })();
            match attach_result {
                Ok(layer) => {
                    crate::debug::record_event(
                        "native_video_layer",
                        "attached Windows DirectComposition Flip-Model layer behind GPUI",
                    );
                    Some(layer)
                }
                Err(err) => {
                    crate::debug::record_event(
                        "native_video_layer",
                        format!("unavailable, falling back to gpui::surface: {err:#}"),
                    );
                    None
                }
            }
        } else {
            crate::debug::record_event(
                "native_video_layer",
                "disabled via REMOTERS_NATIVE_VIDEO_LAYER=0; using gpui::surface",
            );
            None
        };
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        cx.observe_window_bounds(window, |desktop, window, cx| {
            desktop.sync_native_video_layer(window, cx);
        })
        .detach();

        for input in [&address, &code] {
            cx.subscribe_in(
                input,
                window,
                |desktop, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        desktop.connect(window, cx);
                    }
                },
            )
            .detach();
        }
        for input in [
            &account.server_url,
            &account.username,
            &account.display_name,
            &account.password,
            &account.invite_code,
            &account.totp_code,
        ] {
            cx.subscribe_in(input, window, |desktop, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    desktop.account.submit_auth(cx);
                }
            })
            .detach();
        }

        let paste_handle = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            let handled = paste_handle
                .update(cx, |desktop, cx| {
                    desktop.handle_connect_paste_keystroke(&event.keystroke, window, cx)
                })
                .unwrap_or(false);
            if handled {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .detach();

        let mut desktop = Self {
            role: if startup.share {
                Role::Share
            } else {
                Role::Connect
            },
            address,
            code,
            local_ip,
            display,
            virtual_resolution,
            viewer_resolution,
            port,
            view_only: false,
            host_control_mode: startup.control_mode,
            privacy_screen: startup.privacy_screen,
            codec_preference: CodecPreference::Auto,
            hdr_enabled: false,
            fps_cap: None,
            bitrate_mbps: None,
            frame_pacing: viewer::FramePacingMode::default(),
            scanner,
            discovered,
            sharing: None,
            sessions: Vec::new(),
            active_tab: ActiveTab::Home,
            next_session_id: 1,
            remote_focus: cx.focus_handle(),
            approval_focus: cx.focus_handle(),
            screen_bounds: Default::default(),
            pressed_buttons: HashSet::new(),
            modifiers: [false; 4],
            platform_chord_keys: HashSet::new(),
            last_sent_move: None,
            last_clipboard_hash: None,
            status: None,
            reveal: false,
            locale_menu_open: false,
            advanced_options_open: false,
            account,
            update: super::updater::UpdateState::new(),
            previews: crate::preview::PreviewStore::new(),
            wake,
            tray,
            last_tray_snapshot: None,
            allow_quit,
            vsync_frame_scheduled: false,
            service_status,
            service_busy: false,
            service_action_rx: None,
            preferred_ipc_endpoint,
            service_ipc,
            service_synced_config: None,
            service_poll_in_flight: false,
            service_poll_rx: None,
            service_cmd_busy: false,
            service_cmd_rxs: Vec::new(),
            last_account_signed_in,
            last_service_account_sync: None,
            local_approvals,
            local_control_sharing,
            local_webrtc_offer_slot,
            approval_seen_ids: HashSet::new(),
            approval_responding_ids: HashSet::new(),
            approval_last_countdown_sec: None,
            sidecar_target_id: None,
            sidecar_placement: remoters_core::ScreenEdge::Right,
            sidecar_resolution_mode: crate::sidecar::SidecarResolutionMode::MatchLocal,
            kvm_topology: crate::soft_kvm::load_topology(),
            kvm_selected_edge: None,
            soft_kvm: crate::soft_kvm::SoftKvmRuntime::new(),
            share_qr_cache: None,
            fixture_share_invite: None,
            main_window_handle: Some(window.window_handle()),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            native_video_layer,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            native_video_backdrop_transparent: false,
            #[cfg(target_os = "windows")]
            native_video_visible: false,
            #[cfg(target_os = "windows")]
            native_video_presented_key: None,
            #[cfg(target_os = "windows")]
            native_video_viewport_px: None,
        };
        if desktop.service_ipc.is_some() {
            desktop.apply_service_snapshot_to_form(window, cx);
        }
        if let Some(pacing) = startup.pacing {
            desktop.frame_pacing = pacing;
        }
        if let Some(bitrate) = startup.bitrate_mbps {
            desktop.bitrate_mbps = Some(bitrate);
        }
        if let Some(fps) = startup.fps_cap {
            desktop.fps_cap = Some(fps);
        }
        if startup.share {
            if !desktop.is_sharing_active() {
                desktop.share(cx);
            }
            desktop.sync_account_sharing();
            if let Some(path) = &startup.invite_file {
                let contents = if let Some(sharing) = &desktop.sharing {
                    format!(
                        "address={}\ncode={}\ndisplay={}\n",
                        sharing.host.address, sharing.host.code, sharing.display_summary
                    )
                } else if let Some(ipc) = &desktop.service_ipc
                    && ipc.snapshot.sharing
                    && let Some(code) = ipc.snapshot.pairing_code.as_deref()
                {
                    let addr = resolve_service_display_endpoint(&ipc.snapshot);
                    let display = ipc
                        .snapshot
                        .display_target
                        .as_deref()
                        .unwrap_or(i18n::tr().main_display);
                    format!("address={addr}\ncode={code}\ndisplay={display}\n")
                } else if let Some((message, true)) = &desktop.status {
                    format!("error={message}\n")
                } else {
                    format!("error={}\n", i18n::tr().sharing_failed_to_start)
                };
                let _ = std::fs::write(path, contents);
            }
        } else if let Some(addr) = startup.connect {
            let code = startup
                .connect_code
                .clone()
                .or_else(|| std::env::var("REMOTERS_CONNECT_CODE").ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            match code {
                Some(raw_code) => match Pairing::parse(&raw_code) {
                    Ok(pairing) => {
                        let target_key = session_target_key(addr, &raw_code);
                        if let Err(err) = desktop.open_or_focus_session(
                            addr.ip().to_string(),
                            target_key,
                            addr,
                            raw_code,
                            pairing,
                            window,
                            cx,
                        ) {
                            desktop.status = Some((format!("{err:#}"), true));
                        }
                    }
                    Err(err) => desktop.status = Some((format!("{err:#}"), true)),
                },
                None => {
                    desktop.status = Some((
                        "Missing pairing code (--code or REMOTERS_CONNECT_CODE).".into(),
                        true,
                    ));
                }
            }
        }
        if let Some(theme_pref) = startup.theme_override {
            crate::ui::set_theme_preference(theme_pref, Some(window), cx);
        }
        let fixture_scene = startup
            .ui_fixture
            .clone()
            .or_else(|| std::env::var("REMOTERS_UI_FIXTURE").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(scene) = fixture_scene.as_deref() {
            desktop.apply_ui_fixture(scene, window, cx);
        } else {
            let startup_wake = desktop.wake.clone();
            cx.spawn_in(window, async move |handle, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(2500))
                    .await;
                let _ = handle.update(cx, |desktop, cx| {
                    desktop.update.check_for_updates(false, startup_wake);
                    cx.notify();
                });
            })
            .detach();
        }
        desktop.sync_tray();
        desktop
    }

    fn apply_ui_fixture(&mut self, scene: &str, window: &mut Window, cx: &mut Context<Self>) {
        use remoters_core::{
            account::{AccountUser, DeviceRecord},
            update::{ReleaseAsset, ReleaseInfo, UpdateSource},
        };

        let fixture_release = ReleaseInfo {
            version: "0.3.0".to_owned(),
            tag: "v0.3.0".to_owned(),
            title: "Remote.rs v0.3.0".to_owned(),
            notes: "- In-app auto-updater with SHA-256 verification\n- Floating file transfer progress pill with cancel\n- Automatic reconnect on transient network drops\n- Offline Wake-on-LAN & in-session Privacy Screen".to_owned(),
            html_url: "https://cnb.cool/yongtong.me/remote.rs/-/releases/tag/v0.3.0".to_owned(),
            source: UpdateSource::Cnb,
            assets: vec![
                ReleaseAsset {
                    name: "Remote.rs-0.3.0-macos-arm64.dmg".to_owned(),
                    download_url: "https://example.invalid/Remote.rs-0.3.0-macos-arm64.dmg".to_owned(),
                    size: 24_900_000,
                    sha256: Some("0".repeat(64)),
                },
                ReleaseAsset {
                    name: "Remote.rs-Setup-0.3.0-x64.exe".to_owned(),
                    download_url: "https://example.invalid/Remote.rs-Setup-0.3.0-x64.exe".to_owned(),
                    size: 23_800_000,
                    sha256: Some("0".repeat(64)),
                },
            ],
            sha256sums_url: None,
        };

        let fixture_user = AccountUser {
            id: "user-fixture".to_owned(),
            username: "alex".to_owned(),
            display_name: Some("Alex Chen".to_owned()),
            role: "member".to_owned(),
            totp_enabled: true,
            created_at_unix_ms: 0,
        };
        let online_dev = DeviceRecord {
            device_id: "dev-studio-01".to_owned(),
            name: "Studio Mac".to_owned(),
            platform: "macos".to_owned(),
            host_address: Some("198.51.100.14:47821".to_owned()),
            pairing_code: Some("FXTR-MASK-0001".to_owned()),
            sharing: true,
            view_only: false,
            display_label: "Main Display · 2560 × 1440".to_owned(),
            online: true,
            group_name: Some("Studio".to_owned()),
            mac_address: Some("AA:BB:CC:DD:EE:14".to_owned()),
            control_connected: true,
            ..Default::default()
        };
        let offline_dev = DeviceRecord {
            device_id: "dev-lab-02".to_owned(),
            name: "Lab Workstation".to_owned(),
            platform: "windows".to_owned(),
            host_address: Some("198.51.100.42:47821".to_owned()),
            pairing_code: None,
            sharing: false,
            view_only: false,
            display_label: String::new(),
            online: false,
            group_name: Some("Office".to_owned()),
            mac_address: Some("AA:BB:CC:DD:EE:42".to_owned()),
            ..Default::default()
        };

        self.address.update(cx, |input, cx| {
            input.set_value("198.51.100.14:47821", window, cx);
        });
        self.code.update(cx, |input, cx| {
            input.set_value("FXTR-MASK-0001", window, cx);
        });
        self.account.user = Some(fixture_user);
        self.account.devices_loaded = true;
        self.account.devices = vec![online_dev, offline_dev];
        self.update.phase = super::updater::UpdatePhase::Available(fixture_release.clone());

        let make_fixture_tab = |id: u64, title: &str, wake: Arc<Notify>| -> SessionTab {
            let addr = SocketAddrV4::new(std::net::Ipv4Addr::new(198, 51, 100, 14), 47821);
            let reconnect = SessionReconnectParams {
                address: addr,
                pairing_code: "FXTR-MASK-0001".to_owned(),
                title: title.to_owned(),
                codec_preference: CodecPreference::Auto,
                hdr_enabled: false,
                resolution: ViewerResolution::MatchLocal,
                fps_cap: Some(60),
                relay_fallback: None,
                remote_control_device_id: Some("dev-studio-01".to_owned()),
            };
            let viewer = Viewer {
                connection: viewer::Connection::new_detached(wake),
                was_established: true,
                can_control: true,
                auto_control_armed: false,
                paused_by_user: false,
                blur_suspended: false,
                frame: None,
                synthetic_backdrop: true,
                frame_seq: 1,
                static_full_color_enabled: true,
                static_overlay: crate::static_overlay::StaticOverlayState::new(),
                remote_cursor: CursorShape::Arrow,
                remote_cursor_image: None,
                host_cursor_mode: false,
                local_cursor_pos: None,
                audio_muted: false,
                mic_enabled: false,
                remote_privacy_screen: true,
                remote_privacy_busy: false,
                remote_privacy_rx: None,
                quality_expanded: false,
                replay_expanded: false,
                sessions_expanded: false,
                displays_expanded: false,
                host_displays: Vec::new(),
                active_display_id: None,
                resolution: ViewerResolution::MatchLocal,
                fps_cap: Some(60),
                active_bitrate_mbps: Some(50),
                frame_pacing: viewer::FramePacingMode::LowestLatency,
                telemetry: metrics::SessionTelemetry {
                    width: 2560,
                    height: 1440,
                    target_fps: 60,
                    codec: "HEVC",
                    fps: 59.8,
                    video_bps: 28_400_000.0,
                    net_rx_bytes_per_sec: 3_550_000.0,
                    net_tx_bytes_per_sec: 48_000.0,
                    e2e_ms: 9.2,
                    e2e_p95_ms: 11.4,
                    encode_ms: 2.8,
                    decode_ms: 1.9,
                    rtt_ms: 4.1,
                    ..Default::default()
                },
                transfer_notice: None,
                transfer_progress: None,
                large_clipboard_prompt: None,
                controlling: false,
                session_menu_open: false,
                stats_section_open: false,
                stats_hud_open: false,
                menu_dock: None,
                menu_drag: None,
                pill_hovered: true,
                pill_active_at: Instant::now(),
                pill_dimmed: false,
                control_bar_hidden: false,
                replay_preset: remoters_core::replay::ReplayDurationPreset::default(),
                rewind: None,
                replay_save_job: None,
                replay_saved_toast: None,
                replay_scrub_bounds: Rc::new(Cell::new(None)),
                coherence: None,
                sidecar: None,
            };
            SessionTab {
                id,
                title: title.to_owned(),
                target_key: "198.51.100.14:47821|FXTR".to_owned(),
                reconnect,
                viewer,
                reconnecting: None,
                closed_notice: None,
            }
        };

        match scene {
            "update-popover" => {
                self.update.popover_open = true;
            }
            "update-downloading" => {
                self.update.phase = super::updater::UpdatePhase::Downloading {
                    release: fixture_release,
                    downloaded: 14_800_000,
                    total: Some(23_800_000),
                };
                self.update.popover_open = true;
            }
            "wol-offline" => {
                self.account.selection =
                    crate::account_ui::AccountSelection::Device("dev-lab-02".to_owned());
                self.account.wol_feedback = Some((
                    "dev-lab-02".to_owned(),
                    i18n::fmt_wol_sent("AA:BB:CC:DD:EE:42"),
                    false,
                ));
            }
            "session-transfer" => {
                let mut tab = make_fixture_tab(1, "Studio Mac", self.wake.clone());
                tab.viewer.session_menu_open = true;
                tab.viewer.transfer_progress = Some(viewer::TransferProgress {
                    transfer_id: 1,
                    file_name: "project-assets-q4.zip".to_owned(),
                    file_index: 2,
                    total_files: 3,
                    bytes_sent: 19_293_798,
                    total_bytes: 30_198_988,
                    speed_bytes_per_sec: 14.2 * 1024.0 * 1024.0,
                    is_clipboard: false,
                });
                tab.viewer.large_clipboard_prompt = Some(LargeClipboardPrompt {
                    paths: Vec::new(),
                    file_count: 2,
                    total_bytes: 96_888_422,
                    created_at: Instant::now(),
                });
                self.sessions.push(tab);
                self.active_tab = ActiveTab::Session(1);
            }
            "session-replay" => {
                let mut tab = make_fixture_tab(1, "Studio Mac", self.wake.clone());
                tab.viewer.session_menu_open = true;
                tab.viewer.replay_expanded = true;
                tab.viewer.replay_preset = remoters_core::replay::ReplayDurationPreset::Secs60;
                tab.viewer.rewind = Some(crate::replay_dvr::RewindController::fixture(
                    60, 14_200, false,
                ));
                tab.viewer.replay_saved_toast = Some(crate::replay_dvr::SavedClipToast {
                    path: crate::replay_dvr::default_replay_dir()
                        .join("Remote.rs-Replay-20261130-142500.mp4"),
                    duration_secs: 60,
                    size_bytes: 44_879_052,
                    created_at: Instant::now(),
                    persist_for_fixture: true,
                });
                self.sessions.push(tab);
                self.active_tab = ActiveTab::Session(1);
            }
            "session-coherence" => {
                let mut tab = make_fixture_tab(1, "Lab Workstation", self.wake.clone());
                tab.viewer.coherence = Some(crate::coherence::CoherenceClientState::fixture(
                    tab.title.clone(),
                ));
                self.sessions.push(tab);
                self.active_tab = ActiveTab::Session(1);
            }
            "session-reconnecting" => {
                let mut tab = make_fixture_tab(1, "Studio Mac", self.wake.clone());
                tab.viewer.synthetic_backdrop = false;
                tab.reconnecting = Some(SessionReconnectState {
                    attempt: 2,
                    max_attempts: AUTO_RECONNECT_MAX_ATTEMPTS,
                    next_retry_at: Some(Instant::now() + Duration::from_secs(60)),
                    last_error: "Connection timed out after network interface change.".to_owned(),
                    dialing: false,
                });
                self.sessions.push(tab);
                self.active_tab = ActiveTab::Session(1);
            }
            "kvm-sidecar" => {
                let render_rig = DeviceRecord {
                    device_id: "dev-render-03".to_owned(),
                    name: "Render Rig".to_owned(),
                    platform: "linux".to_owned(),
                    host_address: Some("198.51.100.28:47821".to_owned()),
                    pairing_code: Some("FXTR-MASK-0002".to_owned()),
                    sharing: true,
                    view_only: false,
                    display_label: "Main Display · 1920 × 1080".to_owned(),
                    online: true,
                    group_name: Some("Studio".to_owned()),
                    mac_address: Some("AA:BB:CC:DD:EE:28".to_owned()),
                    control_connected: true,
                    ..Default::default()
                };
                self.account.devices.insert(1, render_rig);
                self.role = Role::KvmSidecar;
                self.account.selection = crate::account_ui::AccountSelection::None;
                self.active_tab = ActiveTab::Home;
                self.sidecar_target_id = Some("dev-studio-01".to_owned());
                self.sidecar_placement = remoters_core::ScreenEdge::Right;
                self.sidecar_resolution_mode = crate::sidecar::SidecarResolutionMode::MatchLocal;
                let mut topo = remoters_core::KvmTopology::default();
                topo.set_edge(remoters_core::KvmPeerEdgeConfig {
                    peer_id: "dev-studio-01".to_owned(),
                    peer_label: "Studio Mac".to_owned(),
                    peer_address: "198.51.100.14:47821".to_owned(),
                    edge: remoters_core::ScreenEdge::Right,
                    enabled: true,
                });
                topo.set_edge(remoters_core::KvmPeerEdgeConfig {
                    peer_id: "dev-render-03".to_owned(),
                    peer_label: "Render Rig".to_owned(),
                    peer_address: "198.51.100.28:47821".to_owned(),
                    edge: remoters_core::ScreenEdge::Left,
                    enabled: true,
                });
                topo.edge_lock_enabled = false;
                topo.fullscreen_guard = true;
                self.kvm_topology = topo;
                self.kvm_selected_edge = None;
            }
            "share-qr" => {
                self.role = Role::Share;
                self.account.selection = crate::account_ui::AccountSelection::None;
                self.active_tab = ActiveTab::Home;
                self.reveal = false;
                self.fixture_share_invite = Some(super::qr::FixtureShareInvite {
                    address: "198.51.100.14:47821".to_owned(),
                    code: "0000FixturePairingCode000000000000000000000000000000000000000000000000000001"
                        .to_owned(),
                    display_summary: "Main Display · 2560 × 1440".to_owned(),
                    active_format: Some((2560, 1440, 60)),
                    discoverable_on_lan: true,
                    view_only: false,
                });
            }
            "connect-qr-filled" => {
                self.role = Role::Connect;
                self.account.selection = crate::account_ui::AccountSelection::None;
                self.active_tab = ActiveTab::Home;
                self.address.update(cx, |input, cx| {
                    input.set_value("198.51.100.14:47821", window, cx);
                });
                self.code.update(cx, |input, cx| {
                    input.set_value(
                        "0000FixturePairingCode000000000000000000000000000000000000000000000000000001",
                        window,
                        cx,
                    );
                });
                self.status = Some((i18n::tr().qr_filled_notice.into(), false));
            }
            "auth-register" => {
                self.active_tab = ActiveTab::Home;
                self.account.user = None;
                self.account.devices.clear();
                self.account.devices_loaded = false;
                self.account.selection = crate::account_ui::AccountSelection::Auth;
                self.account.auth_mode = crate::account_ui::AuthMode::Register;
                self.account.auth_error = None;
                self.account.server_url.update(cx, |input, cx| {
                    input.set_value("https://tower.example.invalid", window, cx);
                });
                self.account.username.update(cx, |input, cx| {
                    input.set_value("alex", window, cx);
                });
                self.account.display_name.update(cx, |input, cx| {
                    input.set_value("Alex Chen", window, cx);
                });
            }
            _ => {}
        }
    }

    pub(crate) fn is_ipc_managed(&self) -> bool {
        self.service_ipc.is_some()
    }

    pub(crate) fn is_sharing_active(&self) -> bool {
        self.fixture_share_invite.is_some()
            || resolve_effective_sharing_active(
                self.sharing.is_some(),
                self.service_ipc.as_ref().map(|s| &s.snapshot),
            )
    }

    pub(crate) fn should_allow_window_close(&self) -> bool {
        resolve_should_allow_window_close(
            self.allow_quit.load(std::sync::atomic::Ordering::Acquire),
            self.tray.is_some(),
            self.is_ipc_managed(),
        )
    }

    #[allow(dead_code)]
    pub(crate) fn idle(&self) -> bool {
        self.sharing.is_none()
    }

    pub(crate) fn active_session(&self) -> Option<&SessionTab> {
        match self.active_tab {
            ActiveTab::Home => None,
            ActiveTab::Session(id) => self.sessions.iter().find(|tab| tab.id == id),
        }
    }

    pub(crate) fn active_session_mut(&mut self) -> Option<&mut SessionTab> {
        match self.active_tab {
            ActiveTab::Home => None,
            ActiveTab::Session(id) => self.sessions.iter_mut().find(|tab| tab.id == id),
        }
    }

    pub(crate) fn active_viewer(&self) -> Option<&Viewer> {
        self.active_session().map(|tab| &tab.viewer)
    }

    pub(crate) fn active_viewer_mut(&mut self) -> Option<&mut Viewer> {
        self.active_session_mut().map(|tab| &mut tab.viewer)
    }

    pub(crate) fn is_controlling(&self) -> bool {
        self.active_viewer().is_some_and(|v| v.controlling)
    }

    pub(crate) fn is_native_video_visible(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            self.native_video_layer.is_some()
                && self.active_session().is_some_and(|tab| {
                    tab.closed_notice.is_none()
                        && tab.reconnecting.is_none()
                        && tab.viewer.coherence.is_none()
                        && tab.viewer.display_frame().is_some()
                })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }

    pub(crate) fn set_active_bitrate_mbps(
        &mut self,
        mbps: Option<u16>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.active_bitrate_mbps = mbps;
            viewer.connection.set_bitrate_mbps(mbps);
            if viewer.controlling {
                window.focus(&self.remote_focus);
            }
        }
        cx.notify();
    }

    fn infer_tab_host_os(&self, tab: &SessionTab) -> crate::coherence::RemoteHostOs {
        let platform_hint = tab
            .reconnect
            .remote_control_device_id
            .as_deref()
            .and_then(|dev_id| {
                self.account
                    .devices
                    .iter()
                    .find(|d| d.device_id == dev_id)
                    .map(|d| d.platform.as_str())
            });
        crate::coherence::infer_remote_host_os(platform_hint, &[])
    }

    pub(crate) fn toggle_coherence_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_session().map(|tab| tab.id) else {
            return;
        };
        let currently_on = self
            .active_viewer()
            .is_some_and(|viewer| viewer.coherence.is_some());
        if currently_on {
            self.exit_coherence_mode(window, cx);
        } else {
            self.enter_coherence_mode_for_tab(tab_id, window, cx);
        }
    }

    pub(crate) fn enter_coherence_mode_for_tab(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_os = self
            .sessions
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| self.infer_tab_host_os(t))
            .unwrap_or_default();
        let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.closed_notice.is_some() || tab.reconnecting.is_some() {
            return;
        }
        tab.viewer.session_menu_open = false;
        tab.viewer.controlling = false;
        if tab.viewer.coherence.is_none() {
            let state = crate::coherence::CoherenceClientState::new(
                tab.title.clone(),
                tab.viewer.can_control,
                host_os,
            );
            if let Some(frame) = tab.viewer.frame.as_ref() {
                state.update_frame(frame, tab.viewer.frame_seq);
            }
            tab.viewer.coherence = Some(state);
        }
        tab.viewer.connection.send_coherence_command(
            remoters_core::CoherenceViewerCommand::SetMode { enabled: true },
        );
        tab.viewer
            .connection
            .send_coherence_command(remoters_core::CoherenceViewerCommand::ListApps);
        self.sync_native_video_layer(window, cx);
        cx.notify();
    }

    pub(crate) fn exit_coherence_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_session().map(|tab| tab.id) else {
            return;
        };
        self.exit_coherence_mode_for_tab(tab_id, cx);
        self.sync_native_video_layer(window, cx);
        if let Some(viewer) = self.active_viewer_mut()
            && viewer.can_control
            && !viewer.paused_by_user
        {
            viewer.controlling = true;
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    pub(crate) fn exit_coherence_mode_for_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.close_coherence_windows_for_tab(tab_id, cx);
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id) {
            let was_fixture = tab
                .viewer
                .coherence
                .as_ref()
                .is_some_and(|c| c.fixture_mode);
            tab.viewer.coherence = None;
            if !was_fixture {
                tab.viewer.connection.send_coherence_command(
                    remoters_core::CoherenceViewerCommand::SetMode { enabled: false },
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn close_coherence_windows_for_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let handles: Vec<_> = self
            .sessions
            .iter_mut()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.viewer.coherence.as_mut())
            .map(|c| c.projected_windows.drain().map(|(_, h)| h).collect())
            .unwrap_or_default();
        for handle in handles {
            let _ = handle.update(cx, |_, win, _| {
                win.remove_window();
            });
        }
    }

    pub(crate) fn refresh_coherence_windows_for_tab(
        &mut self,
        tab_id: u64,
        cx: &mut Context<Self>,
    ) {
        let handles: Vec<_> = self
            .sessions
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.viewer.coherence.as_ref())
            .map(|c| c.projected_windows.values().copied().collect())
            .unwrap_or_default();
        for handle in handles {
            let _ = handle.update(cx, |_, win, cx| {
                win.refresh();
                cx.notify();
            });
        }
    }

    pub(crate) fn sync_coherence_windows(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let Some((plan, shared)) = self
            .sessions
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.viewer.coherence.as_ref())
            .filter(|c| !c.fixture_mode)
            .map(|c| {
                let open_ids: HashSet<u64> = c.projected_windows.keys().copied().collect();
                let plan = crate::coherence::reconcile_projected_windows(&c.windows, &open_ids);
                (plan, c.shared.clone())
            })
        else {
            return;
        };

        // 1. Close windows that were closed or minimized remotely.
        for close_id in plan.to_close {
            let removed = self
                .sessions
                .iter_mut()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.viewer.coherence.as_mut())
                .and_then(|c| c.projected_windows.remove(&close_id));
            if let Some(handle) = removed {
                let _ = handle.update(cx, |_, win, _| {
                    win.remove_window();
                });
            }
        }

        let display_bounds = cx
            .displays()
            .into_iter()
            .next()
            .map(|d| d.bounds())
            .unwrap_or_else(|| {
                gpui::Bounds::new(
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    gpui::size(gpui::px(1440.), gpui::px(900.)),
                )
            });
        let screen_left = f32::from(display_bounds.origin.x);
        let screen_top = f32::from(display_bounds.origin.y);
        let local_usable_w = f32::from(display_bounds.size.width).max(320.0);
        let local_usable_h = f32::from(display_bounds.size.height).max(240.0);

        // 2. Open independent native borderless GPUI windows for newly visible remote windows & popups.
        let desktop_handle = cx.entity().downgrade();
        for spec in plan.to_open {
            let wid = spec.descriptor.window_id;
            let (ox, oy, win_w, win_h, proj_scale) = {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                let owner_desc = if spec.descriptor.is_popup {
                    spec.descriptor
                        .owner_id
                        .and_then(|oid| guard.windows.get(&oid).cloned())
                        .or_else(|| {
                            guard
                                .windows
                                .values()
                                .find(|w| !w.is_popup && w.pid != 0 && w.pid == spec.descriptor.pid)
                                .cloned()
                        })
                } else {
                    None
                };
                let (geom, raw_ox, raw_oy) = if let Some(owner) = owner_desc {
                    let owner_scale = guard
                        .projection_scales
                        .get(&owner.window_id)
                        .copied()
                        .unwrap_or(1.0)
                        .max(0.25);
                    let owner_origin = guard
                        .local_origins
                        .get(&owner.window_id)
                        .copied()
                        .unwrap_or((screen_left + 40.0, screen_top + 40.0));
                    let w = ((spec.descriptor.bounds.width as f32 * owner_scale).round())
                        .clamp(24.0, (local_usable_w - 40.0).max(24.0));
                    let h = ((spec.descriptor.bounds.height as f32 * owner_scale).round())
                        .clamp(20.0, (local_usable_h - 60.0).max(20.0));
                    let px = owner_origin.0
                        + (spec.descriptor.bounds.x - owner.bounds.x) as f32 * owner_scale;
                    let py = owner_origin.1
                        + crate::coherence::COHERENCE_WINDOW_CHROME_H as f32
                        + (spec.descriptor.bounds.y - owner.bounds.y) as f32 * owner_scale;
                    (
                        crate::coherence::ProjectedGeometry {
                            width: w,
                            height: h,
                            scale: owner_scale,
                        },
                        px,
                        py,
                    )
                } else {
                    let g = crate::coherence::compute_projected_window_geometry(
                        spec.descriptor.bounds,
                        local_usable_w,
                        local_usable_h,
                        spec.chrome_height,
                        spec.descriptor.is_popup,
                    );
                    let px = screen_left + spec.descriptor.bounds.x as f32 * g.scale;
                    let py = screen_top + spec.descriptor.bounds.y as f32 * g.scale;
                    (g, px, py)
                };
                let total_h = geom.height + spec.chrome_height as f32;
                let max_ox =
                    (screen_left + local_usable_w - geom.width - 12.0).max(screen_left + 12.0);
                let max_oy = (screen_top + local_usable_h - total_h - 12.0).max(screen_top + 28.0);
                let ox = raw_ox.clamp(screen_left + 12.0, max_ox);
                let oy = raw_oy.clamp(screen_top + 28.0, max_oy);
                guard.local_origins.insert(wid, (ox, oy));
                guard.projection_scales.insert(wid, geom.scale);
                (ox, oy, geom.width, total_h, geom.scale)
            };
            let _ = proj_scale;
            let origin = gpui::point(gpui::px(ox), gpui::px(oy));
            let win_size = gpui::size(gpui::px(win_w), gpui::px(win_h));
            let kind = if spec.descriptor.is_popup {
                gpui::WindowKind::PopUp
            } else {
                gpui::WindowKind::Normal
            };
            let shared_clone = shared.clone();
            let desktop_clone = desktop_handle.clone();
            let close_desktop = desktop_handle.clone();
            let opened = cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                        origin, win_size,
                    ))),
                    titlebar: None,
                    window_decorations: Some(gpui::WindowDecorations::Client),
                    kind,
                    focus: spec.descriptor.is_focused && !spec.descriptor.is_popup,
                    ..Default::default()
                },
                move |win, app| {
                    crate::ui::sync_theme(Some(win), app);
                    win.on_window_should_close(app, move |_, cx| {
                        let _ = close_desktop.update(cx, |desktop, _| {
                            desktop.coherence_on_local_window_closed(tab_id, wid);
                        });
                        true
                    });
                    app.new(|cx| {
                        crate::ui::coherence_window::CoherenceWindowView::new(
                            tab_id,
                            wid,
                            desktop_clone,
                            shared_clone,
                            cx,
                        )
                    })
                },
            );
            if let Ok(handle) = opened
                && let Some(coherence) = self
                    .sessions
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.viewer.coherence.as_mut())
            {
                coherence.projected_windows.insert(wid, handle);
            }
        }

        // 3. Refresh existing projected windows (and sync size or host-driven origin moves).
        for spec in plan.to_update {
            let wid = spec.descriptor.window_id;
            let handle = self
                .sessions
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.viewer.coherence.as_ref())
                .and_then(|c| c.projected_windows.get(&wid).copied());
            if let Some(handle) = handle {
                let (suppressed, target_w, target_h, next_origin) = {
                    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let suppressed = guard
                        .suppress_host_bounds_until
                        .get(&wid)
                        .is_some_and(|until| *until > Instant::now());
                    let host_delta = guard.host_deltas.remove(&wid).unwrap_or((0, 0));

                    let owner_desc = if spec.descriptor.is_popup {
                        spec.descriptor
                            .owner_id
                            .and_then(|oid| guard.windows.get(&oid).cloned())
                            .or_else(|| {
                                guard
                                    .windows
                                    .values()
                                    .find(|w| {
                                        !w.is_popup && w.pid != 0 && w.pid == spec.descriptor.pid
                                    })
                                    .cloned()
                            })
                    } else {
                        None
                    };
                    let (geom, computed_origin) = if let Some(owner) = owner_desc {
                        let owner_scale = guard
                            .projection_scales
                            .get(&owner.window_id)
                            .copied()
                            .unwrap_or(1.0)
                            .max(0.25);
                        let owner_origin = guard
                            .local_origins
                            .get(&owner.window_id)
                            .copied()
                            .unwrap_or((screen_left + 40.0, screen_top + 40.0));
                        let w = ((spec.descriptor.bounds.width as f32 * owner_scale).round())
                            .clamp(24.0, (local_usable_w - 40.0).max(24.0));
                        let h = ((spec.descriptor.bounds.height as f32 * owner_scale).round())
                            .clamp(20.0, (local_usable_h - 60.0).max(20.0));
                        let ox = owner_origin.0
                            + (spec.descriptor.bounds.x - owner.bounds.x) as f32 * owner_scale;
                        let oy = owner_origin.1
                            + crate::coherence::COHERENCE_WINDOW_CHROME_H as f32
                            + (spec.descriptor.bounds.y - owner.bounds.y) as f32 * owner_scale;
                        guard.projection_scales.insert(wid, owner_scale);
                        (
                            crate::coherence::ProjectedGeometry {
                                width: w,
                                height: h,
                                scale: owner_scale,
                            },
                            Some((ox, oy)),
                        )
                    } else {
                        let g = crate::coherence::compute_projected_window_geometry(
                            spec.descriptor.bounds,
                            local_usable_w,
                            local_usable_h,
                            spec.chrome_height,
                            spec.descriptor.is_popup,
                        );
                        if !suppressed {
                            guard.projection_scales.insert(wid, g.scale);
                        }
                        let shifted = if !suppressed && (host_delta.0 != 0 || host_delta.1 != 0) {
                            guard.local_origins.get(&wid).copied().map(|(ox, oy)| {
                                let total_h = g.height + spec.chrome_height as f32;
                                let max_ox = (screen_left + local_usable_w - g.width - 12.0)
                                    .max(screen_left + 12.0);
                                let max_oy = (screen_top + local_usable_h - total_h - 12.0)
                                    .max(screen_top + 28.0);
                                (
                                    (ox + host_delta.0 as f32 * g.scale)
                                        .clamp(screen_left + 12.0, max_ox),
                                    (oy + host_delta.1 as f32 * g.scale)
                                        .clamp(screen_top + 28.0, max_oy),
                                )
                            })
                        } else {
                            None
                        };
                        (g, shifted)
                    };
                    if let Some(origin) = computed_origin {
                        guard.local_origins.insert(wid, origin);
                    }
                    (
                        suppressed,
                        geom.width,
                        geom.height + spec.chrome_height as f32,
                        computed_origin,
                    )
                };
                let _ = handle.update(cx, |_, win, cx| {
                    if !suppressed {
                        let cur = win.bounds();
                        if (f32::from(cur.size.width) - target_w).abs() > 2.0
                            || (f32::from(cur.size.height) - target_h).abs() > 2.0
                        {
                            win.resize(gpui::size(gpui::px(target_w), gpui::px(target_h)));
                        }
                        if let Some((ox, oy)) = next_origin
                            && ((f32::from(cur.origin.x) - ox).abs() > 1.0
                                || (f32::from(cur.origin.y) - oy).abs() > 1.0)
                        {
                            win.move_to(gpui::point(gpui::px(ox), gpui::px(oy)));
                        }
                    }
                    win.refresh();
                    cx.notify();
                });
            }
        }
    }

    fn coherence_on_local_window_closed(&mut self, tab_id: u64, window_id: u64) {
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            && let Some(coherence) = tab.viewer.coherence.as_mut()
        {
            coherence.projected_windows.remove(&window_id);
        }
    }

    pub(crate) fn toggle_coherence_launcher(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            && let Some(coherence) = tab.viewer.coherence.as_mut()
        {
            coherence.launcher_open = !coherence.launcher_open;
            if coherence.launcher_open && !coherence.fixture_mode && coherence.apps.is_empty() {
                coherence.apps_loading = true;
                tab.viewer
                    .connection
                    .send_coherence_command(remoters_core::CoherenceViewerCommand::ListApps);
            }
            cx.notify();
        }
    }

    pub(crate) fn coherence_refresh_apps(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            && let Some(coherence) = tab.viewer.coherence.as_mut()
        {
            if coherence.fixture_mode {
                return;
            }
            coherence.apps_loading = true;
            tab.viewer
                .connection
                .send_coherence_command(remoters_core::CoherenceViewerCommand::ListApps);
            cx.notify();
        }
    }

    pub(crate) fn coherence_launch_app(
        &mut self,
        tab_id: u64,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            && tab.viewer.can_control
            && let Some(coherence) = tab.viewer.coherence.as_mut()
        {
            coherence.launcher_open = false;
            if !coherence.fixture_mode {
                tab.viewer.connection.send_coherence_command(
                    remoters_core::CoherenceViewerCommand::LaunchApp { app_id },
                );
            }
            cx.notify();
        }
    }

    pub(crate) fn coherence_focus_window(&mut self, tab_id: u64, window_id: u64) {
        if let Some(tab) = self.sessions.iter().find(|t| t.id == tab_id)
            && tab.viewer.can_control
            && !tab
                .viewer
                .coherence
                .as_ref()
                .is_some_and(|c| c.fixture_mode)
        {
            tab.viewer.connection.send_coherence_command(
                remoters_core::CoherenceViewerCommand::FocusWindow { window_id },
            );
        }
    }

    pub(crate) fn coherence_move_resize_window(
        &mut self,
        tab_id: u64,
        window_id: u64,
        bounds: remoters_core::CoherenceWindowRect,
    ) {
        if let Some(tab) = self.sessions.iter().find(|t| t.id == tab_id)
            && tab.viewer.can_control
            && !tab
                .viewer
                .coherence
                .as_ref()
                .is_some_and(|c| c.fixture_mode)
        {
            tab.viewer.connection.send_coherence_command(
                remoters_core::CoherenceViewerCommand::MoveResizeWindow { window_id, bounds },
            );
        }
    }

    pub(crate) fn coherence_set_window_state(
        &mut self,
        tab_id: u64,
        window_id: u64,
        state: remoters_core::CoherenceWindowState,
    ) {
        if let Some(tab) = self.sessions.iter().find(|t| t.id == tab_id)
            && tab.viewer.can_control
            && !tab
                .viewer
                .coherence
                .as_ref()
                .is_some_and(|c| c.fixture_mode)
        {
            tab.viewer.connection.send_coherence_command(
                remoters_core::CoherenceViewerCommand::SetWindowState { window_id, state },
            );
        }
    }

    pub(crate) fn coherence_close_window(&mut self, tab_id: u64, window_id: u64) {
        if let Some(tab) = self.sessions.iter().find(|t| t.id == tab_id)
            && tab.viewer.can_control
            && !tab
                .viewer
                .coherence
                .as_ref()
                .is_some_and(|c| c.fixture_mode)
        {
            tab.viewer.connection.send_coherence_command(
                remoters_core::CoherenceViewerCommand::CloseWindow { window_id },
            );
        }
    }

    pub(crate) fn coherence_drop_files(
        &mut self,
        tab_id: u64,
        window_id: u64,
        paths: &gpui::ExternalPaths,
        drop_point: Option<(f32, f32)>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.closed_notice.is_some() || tab.reconnecting.is_some() {
            return;
        }
        if !tab.viewer.can_control {
            tab.viewer.transfer_notice = Some((
                i18n::tr().view_only_file_drop_disabled.into(),
                true,
                false,
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        tab.viewer.connection.send_coherence_command(
            remoters_core::CoherenceViewerCommand::FocusWindow { window_id },
        );
        tab.viewer.large_clipboard_prompt = None;
        match crate::clipboard::collect_drop_entries(paths.paths()) {
            Ok(entries) => {
                tab.viewer.transfer_notice = None;
                let _ = tab.viewer.connection.send_files(entries, drop_point);
            }
            Err(error) => {
                tab.viewer.transfer_notice =
                    Some((format!("{error:#}"), true, false, Instant::now()));
            }
        }
        cx.notify();
    }

    pub(crate) fn set_locale(
        &mut self,
        locale: i18n::Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locale_menu_open = false;
        if i18n::locale() == locale {
            cx.notify();
            return;
        }
        i18n::set_locale(locale);
        let s = i18n::tr();
        self.code.update(cx, |input, cx| {
            input.set_placeholder(s.pairing_code_placeholder, window, cx);
        });
        self.account.username.update(cx, |input, cx| {
            input.set_placeholder(s.username_placeholder, window, cx);
        });
        self.account.password.update(cx, |input, cx| {
            input.set_placeholder(s.password, window, cx);
        });
        self.account.display_name.update(cx, |input, cx| {
            input.set_placeholder(s.display_name_placeholder, window, cx);
        });
        self.account.totp_code.update(cx, |input, cx| {
            input.set_placeholder(s.totp_code_placeholder, window, cx);
        });
        self.account.invite_code.update(cx, |input, cx| {
            input.set_placeholder(s.invite_code_placeholder, window, cx);
        });
        self.refresh_displays(window, cx);
        self.refresh_resolution_choices(window, cx);
        self.sync_tray();
        cx.notify();
    }

    pub(crate) fn set_privacy_screen(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.privacy_screen = enabled;
        if self.service_ipc.is_some() {
            self.send_service_privacy_screen(enabled, cx);
        } else if let Some(sharing) = &self.sharing {
            sharing.host.set_privacy_screen(enabled);
        }
        cx.notify();
    }

    pub(crate) fn set_host_control_mode(&mut self, mode: HostControlMode, cx: &mut Context<Self>) {
        self.host_control_mode = mode;
        if self.service_ipc.is_some() {
            self.send_service_control_mode(mode, cx);
        } else if let Some(sharing) = &self.sharing {
            sharing.host.set_control_mode(mode);
        }
        cx.notify();
    }

    pub(crate) fn privacy_screen_status_label(&self) -> Option<&'static str> {
        if let Some(ipc) = &self.service_ipc {
            return privacy_screen_status_label(
                ipc.snapshot.privacy_screen,
                ipc.snapshot.viewer_count > 0,
            );
        }
        let connected = self
            .sharing
            .as_ref()
            .is_some_and(|sharing| !sharing.peers.is_empty());
        privacy_screen_status_label(self.privacy_screen, connected)
    }

    pub(crate) fn set_frame_pacing(
        &mut self,
        mode: viewer::FramePacingMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.frame_pacing = mode;
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.frame_pacing = mode;
            viewer.connection.set_frame_pacing(mode);
            if viewer.controlling {
                window.focus(&self.remote_focus);
            }
        }
        cx.notify();
    }
}

#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn extract_win32_hwnd(window: &Window) -> anyhow::Result<isize> {
    use gpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window)
        .map_err(|err| anyhow::anyhow!("Could not query Win32 window handle: {err}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Ok(win32.hwnd.get()),
        other => anyhow::bail!("Expected Win32 window handle, got {other:?}"),
    }
}

pub(crate) fn resolve_should_allow_window_close(
    allow_quit: bool,
    has_tray: bool,
    ipc_managed: bool,
) -> bool {
    allow_quit || !has_tray || ipc_managed
}

pub(crate) fn resolve_suppress_idle_heartbeat(
    ipc_managed: bool,
    platform_status: crate::host_service::ServicePlatformStatus,
) -> bool {
    ipc_managed || platform_status.is_running()
}

pub(crate) fn resolve_effective_sharing_active(
    local_sharing: bool,
    ipc_snapshot: Option<&crate::host_service::HostServiceSnapshot>,
) -> bool {
    match ipc_snapshot {
        Some(snapshot) => snapshot.sharing,
        None => local_sharing,
    }
}

pub(crate) fn resolve_tray_sharing_state(
    local_sharing_peers: Option<usize>,
    ipc_snapshot: Option<&crate::host_service::HostServiceSnapshot>,
) -> (bool, usize) {
    if let Some(snapshot) = ipc_snapshot {
        return (snapshot.sharing, snapshot.viewer_count);
    }
    match local_sharing_peers {
        Some(peers) => (true, peers),
        None => (false, 0),
    }
}

pub(crate) fn resolve_service_display_endpoint(
    snapshot: &crate::host_service::HostServiceSnapshot,
) -> String {
    if let Some(bind) = snapshot
        .bind_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return bind.to_owned();
    }
    snapshot
        .lan_addresses
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

pub(crate) fn resolve_service_peers(
    snapshot: &crate::host_service::HostServiceSnapshot,
) -> Vec<crate::host_service::PeerSessionInfo> {
    if !snapshot.peers.is_empty() {
        return snapshot.peers.clone();
    }
    snapshot
        .peer_addresses
        .iter()
        .map(|addr| crate::host_service::PeerSessionInfo {
            address: addr.clone(),
            is_controller: false,
        })
        .collect()
}

pub(crate) fn session_target_key(address: SocketAddrV4, pairing_code: &str) -> String {
    format!("{address}|{}", pairing_code.trim())
}

pub(crate) fn find_live_session_by_target<'a, T>(
    tabs: &'a [T],
    target_key: &str,
    inspect: impl Fn(&T) -> (&str, bool),
) -> Option<usize> {
    tabs.iter().position(|tab| {
        let (key, closed) = inspect(tab);
        !closed && key == target_key
    })
}

pub(crate) fn next_active_tab_after_close(
    tab_ids: &[u64],
    closed_index: usize,
    current: ActiveTab,
) -> ActiveTab {
    let Some(&closed_id) = tab_ids.get(closed_index) else {
        return current;
    };
    if current != ActiveTab::Session(closed_id) {
        return current;
    }
    if let Some(&next_id) = tab_ids.get(closed_index + 1) {
        ActiveTab::Session(next_id)
    } else if closed_index > 0 {
        ActiveTab::Session(tab_ids[closed_index - 1])
    } else {
        ActiveTab::Home
    }
}

pub(crate) fn effective_audio_muted(
    tab_id: u64,
    user_muted: bool,
    is_closed: bool,
    active_tab: ActiveTab,
) -> bool {
    is_closed || active_tab != ActiveTab::Session(tab_id) || user_muted
}

pub(crate) fn privacy_screen_status_label(
    enabled: bool,
    viewer_connected: bool,
) -> Option<&'static str> {
    if !enabled {
        return None;
    }
    let s = i18n::tr();
    Some(if viewer_connected {
        s.privacy_screen_active
    } else {
        s.privacy_screen_armed
    })
}

pub(crate) fn should_restore_control_on_focus(
    can_control: bool,
    paused_by_user: bool,
    blur_suspended: bool,
    auto_control_armed: bool,
) -> bool {
    can_control && !paused_by_user && (blur_suspended || auto_control_armed)
}

pub(crate) fn update_reconnect_params(
    params: &mut SessionReconnectParams,
    next_resolution: Option<ViewerResolution>,
    next_fps_cap: Option<Option<u16>>,
) -> bool {
    let mut changed = false;
    if let Some(resolution) = next_resolution
        && params.resolution != resolution
    {
        params.resolution = resolution;
        changed = true;
    }
    if let Some(fps_cap) = next_fps_cap
        && params.fps_cap != fps_cap
    {
        params.fps_cap = fps_cap;
        changed = true;
    }
    changed
}

pub(crate) fn build_reconnect_stream_preference(
    params: &SessionReconnectParams,
    bitrate_mbps: Option<u16>,
    resolve_display: impl FnOnce(ViewerResolution) -> Option<DisplayPreference>,
) -> StreamPreference {
    let display = resolve_display(params.resolution).map(|mut pref| {
        if let Some(fps) = params.fps_cap {
            pref.frames_per_second = fps.clamp(30, remoters_core::video::MAX_FPS);
        }
        pref
    });
    build_stream_preference(
        display,
        params.codec_preference,
        params.fps_cap,
        bitrate_mbps,
        params.hdr_enabled,
    )
}

pub(crate) fn build_stream_preference(
    display: Option<DisplayPreference>,
    codec: CodecPreference,
    fps_cap: Option<u16>,
    bitrate_mbps: Option<u16>,
    hdr: bool,
) -> StreamPreference {
    StreamPreference {
        display,
        codec,
        max_fps: fps_cap.map(|fps| fps.clamp(30, remoters_core::video::MAX_FPS)),
        target_bitrate_mbps: bitrate_mbps.map(|mbps| mbps.clamp(5, 150)),
        supported_codecs: 0,
        hdr,
        input_only: false,
    }
}

pub(crate) fn is_permanent_disconnect_error(error_message: &str) -> bool {
    let lower = error_message.to_ascii_lowercase();
    [
        "pairing",
        "invalid code",
        "unauthorized",
        "forbidden",
        "http 401",
        "http 403",
        "401 ",
        "403 ",
        "authentication",
        "denied",
        "rejected",
        "approval",
        "protocol",
        "version mismatch",
        "alpn",
        "certificate",
        "tls",
        "kicked",
        "disconnected by host",
        "host stopped",
        "decoder panicked",
        "direct3d",
        "no video device",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(crate) fn should_auto_reconnect_on_close(
    was_established: bool,
    already_reconnecting: bool,
    error_message: Option<&str>,
) -> bool {
    if !was_established && !already_reconnecting {
        return false;
    }
    let Some(message) = error_message else {
        return false;
    };
    !is_permanent_disconnect_error(message)
}

pub(crate) fn auto_reconnect_delay_for_attempt(attempt: u8) -> Duration {
    let idx = attempt
        .saturating_sub(1)
        .min((AUTO_RECONNECT_BACKOFF_SECS.len() - 1) as u8) as usize;
    Duration::from_secs(AUTO_RECONNECT_BACKOFF_SECS[idx])
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddrV4};

    use remoters_core::session::{CodecPreference, DisplayPreference};

    use super::{
        AUTO_RECONNECT_MAX_ATTEMPTS, ActiveTab, SessionReconnectParams,
        auto_reconnect_delay_for_attempt, build_reconnect_stream_preference,
        build_stream_preference, effective_audio_muted, find_live_session_by_target,
        is_permanent_disconnect_error, next_active_tab_after_close, privacy_screen_status_label,
        session_target_key, should_auto_reconnect_on_close, should_restore_control_on_focus,
        update_reconnect_params,
    };
    use crate::{
        i18n::{Locale, with_locale_for_test},
        platform::display::{ViewerResolution, VirtualSpec},
    };

    #[test]
    fn auto_reconnect_classifies_transient_vs_permanent_errors_and_backoff() {
        // Initial connection failure before session was ever established never auto-reconnects.
        assert!(!should_auto_reconnect_on_close(
            false,
            false,
            Some("Connection timed out")
        ));
        // Clean host shutdown (Ok(())) never auto-reconnects.
        assert!(!should_auto_reconnect_on_close(true, false, None));
        assert!(!should_auto_reconnect_on_close(true, true, None));

        // Pairing, auth, and host-denied approval errors never auto-reconnect.
        for permanent in [
            "QUIC pairing was not accepted: bad secret",
            "Invalid pairing code.",
            "Host denied the connection approval request.",
            "HTTP 403 Forbidden",
            "HTTP 401 Unauthorized",
            "Peer rejected the session",
            "Protocol version mismatch",
            "TLS certificate verification failed",
            "The video decoder panicked.",
        ] {
            assert!(
                is_permanent_disconnect_error(permanent),
                "expected permanent error for: {permanent}"
            );
            assert!(
                !should_auto_reconnect_on_close(true, false, Some(permanent)),
                "must not auto-reconnect on: {permanent}"
            );
            assert!(
                !should_auto_reconnect_on_close(true, true, Some(permanent)),
                "must abort reconnect loop on: {permanent}"
            );
        }

        // Transient network drops DO auto-reconnect on established sessions or mid-retry.
        for transient in [
            "connection lost",
            "timed out waiting for peer",
            "network is unreachable",
            "connection reset by peer",
            "broken pipe",
            "unexpected EOF while reading frame",
        ] {
            assert!(
                should_auto_reconnect_on_close(true, false, Some(transient)),
                "expected auto-reconnect for: {transient}"
            );
            assert!(
                should_auto_reconnect_on_close(false, true, Some(transient)),
                "expected continued reconnect for: {transient}"
            );
        }

        // Exponential backoff schedule: 1s -> 2s -> 4s -> 8s (max 4 attempts).
        assert_eq!(AUTO_RECONNECT_MAX_ATTEMPTS, 4);
        assert_eq!(
            auto_reconnect_delay_for_attempt(1),
            std::time::Duration::from_secs(1)
        );
        assert_eq!(
            auto_reconnect_delay_for_attempt(2),
            std::time::Duration::from_secs(2)
        );
        assert_eq!(
            auto_reconnect_delay_for_attempt(3),
            std::time::Duration::from_secs(4)
        );
        assert_eq!(
            auto_reconnect_delay_for_attempt(4),
            std::time::Duration::from_secs(8)
        );
    }

    #[test]
    fn reconnect_params_update_in_place_and_build_stream_preference() {
        let addr = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 47821);
        let mut params = SessionReconnectParams {
            address: addr,
            pairing_code: "PAIR-CODE".into(),
            title: "Workstation".into(),
            codec_preference: CodecPreference::Hevc,
            hdr_enabled: true,
            resolution: ViewerResolution::MatchLocal,
            fps_cap: None,
            relay_fallback: None,
            remote_control_device_id: None,
        };

        // No-op when setting identical values.
        assert!(!update_reconnect_params(
            &mut params,
            Some(ViewerResolution::MatchLocal),
            None
        ));
        assert!(!update_reconnect_params(&mut params, None, Some(None)));

        // Switching to 1440p + 120 Hz updates params while keeping host identity and codec/HDR.
        let qhd = ViewerResolution::Fixed(VirtualSpec {
            width: 2560,
            height: 1440,
            fps: 60,
        });
        assert!(update_reconnect_params(&mut params, Some(qhd), None));
        assert!(update_reconnect_params(&mut params, None, Some(Some(120))));
        assert_eq!(params.address, addr);
        assert_eq!(params.pairing_code, "PAIR-CODE");
        assert_eq!(params.title, "Workstation");
        assert_eq!(params.codec_preference, CodecPreference::Hevc);
        assert!(params.hdr_enabled);

        let pref_120 =
            build_reconnect_stream_preference(&params, Some(80), |choice| match choice {
                ViewerResolution::Fixed(spec) => {
                    DisplayPreference::normalized(spec.width, spec.height, spec.fps as u16).ok()
                }
                ViewerResolution::MatchLocal => DisplayPreference::normalized(3024, 1900, 120).ok(),
                ViewerResolution::HostDefault => None,
            });
        assert_eq!(
            pref_120.display,
            Some(DisplayPreference {
                width: 2560,
                height: 1440,
                frames_per_second: 120,
            })
        );
        assert_eq!(pref_120.max_fps, Some(120));
        assert_eq!(pref_120.target_bitrate_mbps, Some(80));
        assert_eq!(pref_120.codec, CodecPreference::Hevc);
        assert!(pref_120.hdr);
        assert!(pref_120.validate().is_ok());

        // Switching to Host default clears DisplayPreference while retaining FPS cap.
        assert!(update_reconnect_params(
            &mut params,
            Some(ViewerResolution::HostDefault),
            Some(Some(90))
        ));
        let pref_host_default =
            build_reconnect_stream_preference(&params, None, |choice| match choice {
                ViewerResolution::HostDefault => None,
                _ => DisplayPreference::normalized(1920, 1080, 60).ok(),
            });
        assert_eq!(pref_host_default.display, None);
        assert_eq!(pref_host_default.max_fps, Some(90));
        assert_eq!(pref_host_default.target_bitrate_mbps, None);
        assert!(pref_host_default.validate().is_ok());
    }

    #[test]
    fn privacy_screen_status_label_reflects_enabled_and_connection_state() {
        with_locale_for_test(Locale::En, || {
            assert_eq!(privacy_screen_status_label(false, false), None);
            assert_eq!(privacy_screen_status_label(false, true), None);
            assert_eq!(
                privacy_screen_status_label(true, false),
                Some("Privacy screen ready")
            );
            assert_eq!(
                privacy_screen_status_label(true, true),
                Some("Privacy screen active")
            );
        });
        with_locale_for_test(Locale::ZhCn, || {
            assert_eq!(
                privacy_screen_status_label(true, false),
                Some("隐私屏保待命")
            );
            assert_eq!(
                privacy_screen_status_label(true, true),
                Some("隐私屏保生效中")
            );
        });
    }

    #[derive(Clone)]
    struct MockTab {
        id: u64,
        key: String,
        user_muted: bool,
        closed: bool,
    }

    #[test]
    fn build_stream_preference_defaults_and_explicit_choices_are_valid() {
        let defaults = build_stream_preference(None, CodecPreference::Auto, None, None, false);
        assert_eq!(defaults.display, None);
        assert_eq!(defaults.codec, CodecPreference::Auto);
        assert_eq!(defaults.max_fps, None);
        assert_eq!(defaults.target_bitrate_mbps, None);
        assert!(!defaults.hdr);
        assert!(defaults.validate().is_ok());

        let display = Some(DisplayPreference::new(2560, 1440, 120).expect("valid display"));
        let custom =
            build_stream_preference(display, CodecPreference::Hevc, Some(120), Some(80), true);
        assert_eq!(custom.display, display);
        assert_eq!(custom.codec, CodecPreference::Hevc);
        assert_eq!(custom.max_fps, Some(120));
        assert_eq!(custom.target_bitrate_mbps, Some(80));
        assert!(custom.hdr);
        assert!(custom.validate().is_ok());

        let av1 = build_stream_preference(None, CodecPreference::Av1, Some(120), Some(60), true);
        assert_eq!(av1.codec, CodecPreference::Av1);
        assert!(av1.hdr);
        assert!(av1.validate().is_ok());

        let h264 = build_stream_preference(None, CodecPreference::H264, Some(60), Some(25), false);
        assert_eq!(h264.codec, CodecPreference::H264);
        assert_eq!(h264.max_fps, Some(60));
        assert_eq!(h264.target_bitrate_mbps, Some(25));
        assert!(!h264.hdr);
        assert!(h264.validate().is_ok());
    }

    #[test]
    fn build_stream_preference_clamps_out_of_range_values() {
        let clamped =
            build_stream_preference(None, CodecPreference::Auto, Some(10), Some(500), false);
        assert_eq!(clamped.max_fps, Some(30));
        assert_eq!(clamped.target_bitrate_mbps, Some(150));
        assert!(clamped.validate().is_ok());

        let high =
            build_stream_preference(None, CodecPreference::Auto, Some(320), Some(150), false);
        assert_eq!(high.max_fps, Some(320));
        assert!(high.validate().is_ok());

        let clamped_high =
            build_stream_preference(None, CodecPreference::Auto, Some(500), Some(150), false);
        assert_eq!(clamped_high.max_fps, Some(360));
        assert!(clamped_high.validate().is_ok());
    }

    #[test]
    fn multi_tab_lifecycle_handles_add_switch_dedup_and_close_neighbors() {
        let host_a = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 10), 47821);
        let host_b = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 47821);
        let host_c = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 30), 47821);

        let mut tabs = vec![
            MockTab {
                id: 1,
                key: session_target_key(host_a, "CODE-A"),
                user_muted: false,
                closed: false,
            },
            MockTab {
                id: 2,
                key: session_target_key(host_b, "CODE-B"),
                user_muted: true,
                closed: false,
            },
            MockTab {
                id: 3,
                key: session_target_key(host_c, "CODE-C"),
                user_muted: false,
                closed: true,
            },
        ];

        // Duplicate live target focuses existing tab; closed target is not reused.
        let key_a = session_target_key(host_a, " CODE-A ");
        assert_eq!(
            find_live_session_by_target(&tabs, &key_a, |t| (&t.key, t.closed)),
            Some(0)
        );
        let key_c = session_target_key(host_c, "CODE-C");
        assert_eq!(
            find_live_session_by_target(&tabs, &key_c, |t| (&t.key, t.closed)),
            None
        );

        let ids: Vec<u64> = tabs.iter().map(|t| t.id).collect();
        // Closing a background tab keeps the active tab unchanged.
        assert_eq!(
            next_active_tab_after_close(&ids, 2, ActiveTab::Session(1)),
            ActiveTab::Session(1)
        );
        // Closing the active middle tab activates its right neighbor.
        assert_eq!(
            next_active_tab_after_close(&ids, 1, ActiveTab::Session(2)),
            ActiveTab::Session(3)
        );
        // Closing the active rightmost tab activates its left neighbor.
        assert_eq!(
            next_active_tab_after_close(&ids, 2, ActiveTab::Session(3)),
            ActiveTab::Session(2)
        );
        // Closing the last remaining active tab returns to Home.
        tabs.truncate(1);
        assert_eq!(
            next_active_tab_after_close(&[1], 0, ActiveTab::Session(1)),
            ActiveTab::Home
        );
    }

    #[test]
    fn background_audio_mute_policy_mutes_inactive_and_restores_active_preference() {
        let tabs = [
            MockTab {
                id: 1,
                key: "a".into(),
                user_muted: false,
                closed: false,
            },
            MockTab {
                id: 2,
                key: "b".into(),
                user_muted: true,
                closed: false,
            },
            MockTab {
                id: 3,
                key: "c".into(),
                user_muted: false,
                closed: true,
            },
        ];

        // On Home: all sessions muted.
        for tab in &tabs {
            assert!(effective_audio_muted(
                tab.id,
                tab.user_muted,
                tab.closed,
                ActiveTab::Home
            ));
        }

        // Session 1 active: unmuted (user preference), Session 2 & 3 muted.
        assert!(!effective_audio_muted(
            1,
            false,
            false,
            ActiveTab::Session(1)
        ));
        assert!(effective_audio_muted(
            2,
            false,
            false,
            ActiveTab::Session(1)
        ));
        assert!(effective_audio_muted(3, false, true, ActiveTab::Session(1)));

        // Session 2 active with user_muted=true: stays muted; Session 1 now background-muted.
        assert!(effective_audio_muted(
            1,
            false,
            false,
            ActiveTab::Session(2)
        ));
        assert!(effective_audio_muted(2, true, false, ActiveTab::Session(2)));

        // Closed active tab stays muted.
        assert!(effective_audio_muted(3, false, true, ActiveTab::Session(3)));
    }

    #[test]
    fn focus_restore_respects_user_pause_vs_blur_suspension() {
        // Suspended by window blur -> refocusing restores control.
        assert!(should_restore_control_on_focus(true, false, true, false));
        // Initial connect auto-control armed -> refocusing restores control.
        assert!(should_restore_control_on_focus(true, false, false, true));
        // Explicitly paused by user (Ctrl+Alt+Esc or Release input) -> stays paused on refocus.
        assert!(!should_restore_control_on_focus(true, true, false, false));
        assert!(!should_restore_control_on_focus(true, true, true, true));
        // View-only viewer never restores control.
        assert!(!should_restore_control_on_focus(false, false, true, true));
    }

    #[test]
    fn ipc_managed_mode_policies_prevent_duplicate_heartbeat_and_allow_clean_window_quit() {
        use super::{
            resolve_effective_sharing_active, resolve_service_display_endpoint,
            resolve_service_peers, resolve_should_allow_window_close,
            resolve_suppress_idle_heartbeat, resolve_tray_sharing_state,
        };
        use crate::host_service::{HostServiceSnapshot, PeerSessionInfo, ServicePlatformStatus};

        // Portable mode with tray hides to tray on close unless allow_quit=true.
        assert!(!resolve_should_allow_window_close(false, true, false));
        assert!(resolve_should_allow_window_close(true, true, false));
        assert!(resolve_should_allow_window_close(false, false, false));
        // IPC Managed Mode allows clean GUI window quit without stopping the service.
        assert!(resolve_should_allow_window_close(false, true, true));

        // Heartbeat suppression: suppressed whenever IPC connected or OS service running.
        assert!(!resolve_suppress_idle_heartbeat(
            false,
            ServicePlatformStatus::NotInstalled
        ));
        assert!(!resolve_suppress_idle_heartbeat(
            false,
            ServicePlatformStatus::Installed { running: false }
        ));
        assert!(resolve_suppress_idle_heartbeat(
            false,
            ServicePlatformStatus::Installed { running: true }
        ));
        assert!(resolve_suppress_idle_heartbeat(
            true,
            ServicePlatformStatus::NotInstalled
        ));

        // Effective sharing state and tray state mirror live service snapshot when connected.
        let mut snap = HostServiceSnapshot {
            running: true,
            sharing: false,
            viewer_count: 0,
            bind_addr: Some("192.168.1.50:47821".into()),
            lan_addresses: vec!["10.0.0.5:47821".into()],
            ..Default::default()
        };
        assert!(!resolve_effective_sharing_active(true, Some(&snap)));
        assert_eq!(resolve_tray_sharing_state(Some(3), Some(&snap)), (false, 0));
        assert_eq!(
            resolve_service_display_endpoint(&snap),
            "192.168.1.50:47821"
        );

        snap.sharing = true;
        snap.viewer_count = 2;
        snap.bind_addr = None;
        snap.peer_addresses = vec!["192.168.1.99:55123".into()];
        assert!(resolve_effective_sharing_active(false, Some(&snap)));
        assert_eq!(resolve_tray_sharing_state(None, Some(&snap)), (true, 2));
        assert_eq!(resolve_service_display_endpoint(&snap), "10.0.0.5:47821");
        assert_eq!(
            resolve_service_peers(&snap),
            vec![PeerSessionInfo {
                address: "192.168.1.99:55123".into(),
                is_controller: false,
            }]
        );

        snap.peers = vec![PeerSessionInfo {
            address: "192.168.1.99:55123".into(),
            is_controller: true,
        }];
        assert_eq!(resolve_service_peers(&snap), snap.peers);

        // Portable fallback without IPC preserves in-process sharing state.
        assert!(resolve_effective_sharing_active(true, None));
        assert!(!resolve_effective_sharing_active(false, None));
        assert_eq!(resolve_tray_sharing_state(Some(1), None), (true, 1));
        assert_eq!(resolve_tray_sharing_state(None, None), (false, 0));
    }

    #[test]
    fn desktop_host_control_handler_supports_in_process_approvals_and_timeout() {
        use crate::{
            account::{HostCommandOutcome, HostControlHandler, LocalSharingSnapshot},
            host_service::{APPROVAL_TIMEOUT_REASON, PendingApprovalRegistry},
        };
        use std::sync::{Arc, Mutex};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let sharing = Arc::new(Mutex::new(LocalSharingSnapshot {
            sharing: true,
            pairing_code: Some("MASK-1234".into()),
            ..Default::default()
        }));
        let approvals = Arc::new(PendingApprovalRegistry::default());
        let handler = super::DesktopHostControlHandler {
            sharing: sharing.clone(),
            approvals: approvals.clone(),
            approval_timeout: std::time::Duration::from_secs(5),
            webrtc_offer_slot: crate::sharing::SharedWebRtcOfferSlot::new(),
        };

        let snap = handler.current_snapshot("dev-local");
        assert!(snap.sharing);
        assert_eq!(snap.pairing_code.as_deref(), Some("MASK-1234"));

        // Interactive approval via in-process handler.
        let rx = rt.block_on(async {
            handler
                .start_approval(
                    "dev-local",
                    "local-req-1".into(),
                    "@bob".into(),
                    "control".into(),
                    Some("192.0.2.42".into()),
                )
                .expect("start_approval returns oneshot")
        });
        assert_eq!(approvals.pending_requests().len(), 1);
        approvals.respond("local-req-1", true, false).unwrap();
        let outcome = rt.block_on(rx).unwrap();
        assert!(matches!(
            outcome,
            HostCommandOutcome::ApprovalDecision {
                approved: true,
                reason: None,
                ..
            }
        ));

        // Fail-closed timeout in in-process handler.
        let fast_handler = super::DesktopHostControlHandler {
            sharing,
            approvals: approvals.clone(),
            approval_timeout: std::time::Duration::from_millis(40),
            webrtc_offer_slot: crate::sharing::SharedWebRtcOfferSlot::new(),
        };
        let timeout_outcome = rt.block_on(async {
            let rx = fast_handler
                .start_approval(
                    "dev-local",
                    "local-req-timeout".into(),
                    "Guest".into(),
                    "view_only".into(),
                    None,
                )
                .unwrap();
            rx.await.unwrap()
        });
        match timeout_outcome {
            HostCommandOutcome::ApprovalDecision {
                approved, reason, ..
            } => {
                assert!(!approved);
                assert_eq!(reason.as_deref(), Some(APPROVAL_TIMEOUT_REASON));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn viewer_display_selection_state_machine_tracks_and_gates_switches() {
        use remoters_core::HostDisplayDescriptor;

        use super::{active_host_display, apply_host_displays, select_display_request};

        let displays = vec![
            HostDisplayDescriptor {
                id: "1".into(),
                label: "Display 1".into(),
                width: 3840,
                height: 2160,
                is_primary: true,
                is_virtual: false,
            },
            HostDisplayDescriptor {
                id: "2".into(),
                label: "Display 2".into(),
                width: 2560,
                height: 1440,
                is_primary: false,
                is_virtual: false,
            },
        ];

        let mut stored = Vec::new();
        let mut active = None;

        // Initial HostDisplays populates state and marks changed.
        assert!(apply_host_displays(
            &mut stored,
            &mut active,
            displays.clone(),
            "1".into()
        ));
        assert_eq!(stored.len(), 2);
        assert_eq!(active.as_deref(), Some("1"));
        assert_eq!(
            active_host_display(&stored, active.as_deref()).map(|d| d.label.as_str()),
            Some("Display 1")
        );

        // Identical update is a no-op.
        assert!(!apply_host_displays(
            &mut stored,
            &mut active,
            displays.clone(),
            "1".into()
        ));

        // Controllable viewer can request switch to another valid display, not the already-active one.
        assert_eq!(
            select_display_request(&stored, active.as_deref(), true, "1"),
            None
        );
        assert_eq!(
            select_display_request(&stored, active.as_deref(), true, "2"),
            Some("2".into())
        );
        assert_eq!(
            select_display_request(&stored, active.as_deref(), true, "999"),
            None
        );

        // View-only viewer cannot issue switch requests.
        assert_eq!(
            select_display_request(&stored, active.as_deref(), false, "2"),
            None
        );

        // Unknown active_id from host falls back to primary display cleanly.
        assert!(apply_host_displays(
            &mut stored,
            &mut active,
            displays.clone(),
            "2".into()
        ));
        assert_eq!(active.as_deref(), Some("2"));
        assert!(apply_host_displays(
            &mut stored,
            &mut active,
            displays,
            "missing".into()
        ));
        assert_eq!(active.as_deref(), Some("1"));

        // Empty list clears active display cleanly.
        assert!(apply_host_displays(
            &mut stored,
            &mut active,
            Vec::new(),
            "".into()
        ));
        assert!(stored.is_empty());
        assert_eq!(active, None);
    }

    #[test]
    fn desktop_host_control_handler_routes_webrtc_offer_through_shared_slot() {
        use crate::account::{HostCommandOutcome, HostControlHandler};

        let slot = crate::sharing::SharedWebRtcOfferSlot::new();
        let handler = super::DesktopHostControlHandler {
            sharing: std::sync::Arc::new(std::sync::Mutex::new(
                crate::account::LocalSharingSnapshot::default(),
            )),
            approvals: std::sync::Arc::new(crate::host_service::PendingApprovalRegistry::new(None)),
            approval_timeout: std::time::Duration::from_secs(5),
            webrtc_offer_slot: slot,
        };
        let outcome = handler.execute_command(
            "dev-mac-gui",
            "req-1",
            remoters_core::account::ServerToHostCommand::WebRtcOffer {
                offer_sdp: "v=0\r\n".to_owned(),
                pairing_code: "TEST-CODE".to_owned(),
                width: Some(1920),
                height: Some(1080),
                max_fps: Some(60),
                codec: None,
                bitrate_mbps: None,
                view_only: false,
                ice_servers: Vec::new(),
            },
        );
        match outcome {
            HostCommandOutcome::WebRtcAnswer(ans) => {
                assert!(!ans.ok);
                assert_eq!(ans.status_code, Some(503));
                assert!(
                    ans.error
                        .as_deref()
                        .is_some_and(|e| e.contains("not currently sharing")),
                    "unexpected error: {:?}",
                    ans.error
                );
            }
            other => panic!("expected WebRtcAnswer, got {other:?}"),
        }
    }
}
