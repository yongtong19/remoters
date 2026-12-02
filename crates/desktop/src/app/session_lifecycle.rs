use std::{
    cell::RefCell,
    collections::HashSet,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, mpsc::channel},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use gpui::{App, Context, Window};
use gpui_component::IndexPath;
use remoters_core::{
    Input,
    account::DeviceRecord,
    network::{
        self, Pairing,
        discovery::{
            DiscoveryBeacon, HostAdvertisement, InterfaceAddress, local_hostname,
            random_instance_id,
        },
    },
    session::{CursorImage, CursorShape},
};

use crate::{
    account::LocalSharingSnapshot,
    account_ui::{AccountSelection, parse_device_connect_target},
    clipboard, codec,
    host_service::{
        HostServiceClient, HostServiceSnapshot, IpcEndpoint, SERVICE_ACCOUNT_SYNC_COOLDOWN,
        ServiceActionResult, ServiceConfig, ServicePlatformStatus, account_sync_fingerprint,
        control_mode_str, service_needs_account_sync,
    },
    i18n, metrics,
    platform::{
        self,
        display::{self, DisplaySource, ViewerResolution, VirtualResolution},
    },
    sharing::{self, HostControlMode, HostDisplayTarget, HostEvent},
    viewer,
};

use super::{
    discovery::{host_platform, local_addresses, local_interface_addresses},
    state::{
        AUTO_RECONNECT_MAX_ATTEMPTS, ActiveTab, CustomCursorRender, Desktop, Role,
        ServiceCommandOutcome, ServiceIpcState, ServicePollUpdate, SessionReconnectParams,
        SessionReconnectState, SessionTab, Sharing, Viewer, auto_reconnect_delay_for_attempt,
        build_reconnect_stream_preference, effective_audio_muted, find_live_session_by_target,
        next_active_tab_after_close, resolve_service_display_endpoint,
        resolve_suppress_idle_heartbeat, resolve_tray_sharing_state, session_target_key,
        should_auto_reconnect_on_close, update_reconnect_params,
    },
};

const RECONNECT_SETTLE_DELAY: Duration = Duration::from_millis(220);
const HOUSEKEEPING_INTERVAL: Duration = Duration::from_millis(350);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HousekeepingDecision {
    RunNow,
    Defer { schedule_after: Option<Duration> },
}

struct HousekeepingGate {
    last_run: Option<Instant>,
    deferred_scheduled: bool,
}

impl HousekeepingGate {
    const fn new() -> Self {
        Self {
            last_run: None,
            deferred_scheduled: false,
        }
    }

    fn decide(&mut self, now: Instant, has_live_session: bool) -> HousekeepingDecision {
        if !has_live_session {
            self.last_run = Some(now);
            self.deferred_scheduled = false;
            return HousekeepingDecision::RunNow;
        }
        match self.last_run {
            Some(prev) => {
                let elapsed = now.saturating_duration_since(prev);
                if elapsed >= HOUSEKEEPING_INTERVAL {
                    self.last_run = Some(now);
                    self.deferred_scheduled = false;
                    HousekeepingDecision::RunNow
                } else {
                    let schedule_after = if self.deferred_scheduled {
                        None
                    } else {
                        self.deferred_scheduled = true;
                        Some(HOUSEKEEPING_INTERVAL.saturating_sub(elapsed))
                    };
                    HousekeepingDecision::Defer { schedule_after }
                }
            }
            None => {
                self.last_run = Some(now);
                self.deferred_scheduled = false;
                HousekeepingDecision::RunNow
            }
        }
    }

    fn mark_timer_fired(&mut self) {
        self.deferred_scheduled = false;
    }
}

thread_local! {
    static HOUSEKEEPING_GATE: RefCell<HousekeepingGate> = const { RefCell::new(HousekeepingGate::new()) };
}

impl Desktop {
    #[allow(clippy::too_many_arguments)]
    fn start_viewer_session(
        &mut self,
        reconnect: &SessionReconnectParams,
        pairing: Pairing,
        bitrate_mbps: Option<u16>,
        frame_pacing: viewer::FramePacingMode,
        audio_muted: bool,
        window: &mut Window,
    ) -> Result<Viewer> {
        let stream_preference = build_reconnect_stream_preference(
            reconnect,
            bitrate_mbps,
            display::resolve_viewer_preference,
        );
        let connection = viewer::Connection::start_with_stream_preference_and_relay(
            reconnect.address,
            pairing,
            stream_preference,
            reconnect.relay_fallback.clone(),
            self.wake.clone(),
            window,
        )?;
        connection.set_frame_pacing(frame_pacing);
        connection.set_audio_muted(audio_muted);
        Ok(Viewer {
            connection,
            was_established: false,
            can_control: false,
            auto_control_armed: true,
            paused_by_user: false,
            blur_suspended: false,
            frame: None,
            synthetic_backdrop: false,
            frame_seq: 0,
            static_full_color_enabled: true,
            static_overlay: crate::static_overlay::StaticOverlayState::new(),
            remote_cursor: CursorShape::Arrow,
            remote_cursor_image: None,
            host_cursor_mode: false,
            local_cursor_pos: None,
            audio_muted,
            mic_enabled: false,
            remote_privacy_screen: false,
            remote_privacy_busy: false,
            remote_privacy_rx: None,
            quality_expanded: false,
            replay_expanded: false,
            sessions_expanded: false,
            displays_expanded: true,
            host_displays: Vec::new(),
            active_display_id: None,
            resolution: reconnect.resolution,
            fps_cap: reconnect.fps_cap,
            active_bitrate_mbps: bitrate_mbps,
            frame_pacing,
            telemetry: metrics::SessionTelemetry::default(),
            transfer_notice: None,
            transfer_progress: None,
            large_clipboard_prompt: None,
            controlling: false,
            session_menu_open: false,
            stats_section_open: false,
            stats_hud_open: false,
            menu_dock: None,
            menu_drag: None,
            pill_hovered: false,
            pill_active_at: Instant::now(),
            pill_dimmed: false,
            control_bar_hidden: false,
            replay_preset: remoters_core::replay::ReplayDurationPreset::default(),
            rewind: None,
            replay_save_job: None,
            replay_saved_toast: None,
            replay_scrub_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            coherence: None,
            sidecar: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_or_focus_session(
        &mut self,
        title: String,
        target_key: String,
        address: SocketAddrV4,
        pairing_code: String,
        pairing: Pairing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<u64> {
        self.open_or_focus_session_with_relay(
            title,
            target_key,
            address,
            pairing_code,
            pairing,
            None,
            None,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_or_focus_session_with_relay(
        &mut self,
        title: String,
        target_key: String,
        address: SocketAddrV4,
        pairing_code: String,
        pairing: Pairing,
        relay_fallback: Option<viewer::RelayFallbackContext>,
        remote_control_device_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<u64> {
        if let Some(index) = find_live_session_by_target(&self.sessions, &target_key, |tab| {
            (&tab.target_key, tab.closed_notice.is_some())
        }) {
            let existing_id = self.sessions[index].id;
            self.activate_tab(ActiveTab::Session(existing_id), window, cx);
            return Ok(existing_id);
        }
        // Remove any previously closed tab for the exact same target before reconnecting.
        self.sessions
            .retain(|tab| !(tab.target_key == target_key && tab.closed_notice.is_some()));

        let resolution = self
            .viewer_resolution
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(ViewerResolution::MatchLocal);
        let reconnect = SessionReconnectParams {
            address,
            pairing_code,
            title: title.clone(),
            codec_preference: self.codec_preference,
            hdr_enabled: self.hdr_enabled,
            resolution,
            fps_cap: self.fps_cap,
            relay_fallback,
            remote_control_device_id,
        };
        let viewer = self.start_viewer_session(
            &reconnect,
            pairing,
            self.bitrate_mbps,
            self.frame_pacing,
            false,
            window,
        )?;
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        self.release_active_input();
        self.sessions.push(SessionTab {
            id,
            title,
            target_key,
            reconnect,
            viewer,
            reconnecting: None,
            closed_notice: None,
        });
        self.active_tab = ActiveTab::Session(id);
        self.sync_session_audio_mute();
        self.sync_native_video_layer(window, cx);
        Ok(id)
    }

    pub(crate) fn set_active_resolution(
        &mut self,
        resolution: ViewerResolution,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconnect_active_session_with_preferences(Some(resolution), None, window, cx);
    }

    pub(crate) fn set_active_fps_cap(
        &mut self,
        fps_cap: Option<u16>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconnect_active_session_with_preferences(None, Some(fps_cap), window, cx);
    }

    pub(crate) fn switch_active_display(
        &mut self,
        display_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut refocus = false;
        let mut switched = false;
        if let Some(viewer) = self.active_viewer_mut() {
            if let Some(target_id) = super::state::select_display_request(
                &viewer.host_displays,
                viewer.active_display_id.as_deref(),
                viewer.can_control,
                &display_id,
            ) {
                viewer.connection.switch_display(target_id.clone());
                viewer.active_display_id = Some(target_id);
                viewer.pill_active_at = Instant::now();
                viewer.pill_dimmed = false;
                switched = true;
            }
            refocus = viewer.controlling;
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        if switched {
            cx.notify();
        }
    }

    pub(crate) fn set_active_replay_preset(
        &mut self,
        preset: remoters_core::replay::ReplayDurationPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut exited_rewind = false;
        let mut refocus = false;
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.replay_preset = preset;
            viewer.connection.replay_dvr().set_preset(preset);
            if !preset.is_enabled() && viewer.rewind.take().is_some() {
                exited_rewind = true;
            }
            refocus = viewer.controlling && viewer.rewind.is_none();
        }
        if exited_rewind {
            self.sync_session_audio_mute();
            self.sync_native_video_layer(window, cx);
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    pub(crate) fn save_instant_replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wake = self.wake.clone();
        let mut refocus = false;
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.session_menu_open = false;
            viewer.pill_active_at = Instant::now();
            viewer.pill_dimmed = false;
            if viewer.replay_save_job.is_some() {
                return;
            }
            if !viewer.replay_preset.is_enabled() && viewer.rewind.is_none() {
                viewer.transfer_notice = Some((
                    i18n::tr().replay_buffer_off_notice.into(),
                    false,
                    false,
                    Instant::now(),
                ));
                cx.notify();
                return;
            }
            let out_dir = crate::replay_dvr::default_replay_dir();
            if let Some(snap) = viewer.rewind.as_ref().and_then(|r| r.snapshot()) {
                viewer.replay_save_job = Some(crate::replay_dvr::ReplayDvr::spawn_save_snapshot(
                    snap, out_dir, wake,
                ));
                viewer.transfer_notice =
                    Some((i18n::tr().replay_saving.into(), false, true, Instant::now()));
            } else {
                let dvr = viewer.connection.replay_dvr();
                if !dvr.status().has_frames() {
                    viewer.transfer_notice = Some((
                        i18n::tr().replay_no_frames.into(),
                        false,
                        false,
                        Instant::now(),
                    ));
                    cx.notify();
                    return;
                }
                let secs = viewer.replay_preset.as_secs().max(1);
                viewer.replay_save_job = Some(dvr.spawn_save_last(secs, out_dir, wake));
                viewer.transfer_notice =
                    Some((i18n::tr().replay_saving.into(), false, true, Instant::now()));
            }
            refocus = viewer.controlling && viewer.rewind.is_none();
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    pub(crate) fn toggle_instant_rewind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_rewound = self
            .active_viewer()
            .is_some_and(|viewer| viewer.rewind.is_some());
        if is_rewound {
            self.exit_instant_rewind(window, cx);
        } else {
            self.enter_instant_rewind(window, cx);
        }
    }

    pub(crate) fn enter_instant_rewind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = self.active_viewer() else {
            return;
        };
        if viewer.rewind.is_some() {
            return;
        }
        if !viewer.replay_preset.is_enabled() {
            if let Some(viewer) = self.active_viewer_mut() {
                viewer.session_menu_open = false;
                viewer.transfer_notice = Some((
                    i18n::tr().replay_buffer_off_notice.into(),
                    false,
                    false,
                    Instant::now(),
                ));
            }
            cx.notify();
            return;
        }
        let dvr = viewer.connection.replay_dvr().clone();
        let saved_audio_muted = viewer.audio_muted;
        let synthetic = viewer.synthetic_backdrop && viewer.frame.is_none();
        let was_controlling = viewer.controlling;
        let preset_secs = viewer.replay_preset.as_secs().max(30);

        if was_controlling {
            self.release(window, cx);
        }

        let rewind_result = if synthetic {
            Ok(crate::replay_dvr::RewindController::fixture(
                preset_secs,
                14_200,
                false,
            ))
        } else {
            let snapshot = dvr.snapshot_all();
            let Some(format) = dvr.format() else {
                if let Some(viewer) = self.active_viewer_mut() {
                    viewer.session_menu_open = false;
                    viewer.transfer_notice = Some((
                        i18n::tr().replay_no_frames.into(),
                        false,
                        false,
                        Instant::now(),
                    ));
                }
                cx.notify();
                return;
            };
            crate::replay_dvr::RewindController::enter(
                snapshot,
                format,
                saved_audio_muted,
                self.wake.clone(),
                window,
            )
        };

        match rewind_result {
            Ok(controller) => {
                if let Some(viewer) = self.active_viewer_mut() {
                    viewer.session_menu_open = false;
                    viewer.pill_active_at = Instant::now();
                    viewer.pill_dimmed = false;
                    viewer.rewind = Some(controller);
                }
                self.sync_session_audio_mute();
                self.sync_native_video_layer(window, cx);
                cx.notify();
            }
            Err(err) => {
                if let Some(viewer) = self.active_viewer_mut() {
                    viewer.session_menu_open = false;
                    viewer.transfer_notice =
                        Some((format!("{err:#}"), false, false, Instant::now()));
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn exit_instant_rewind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut exited = false;
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(rewind) = viewer.rewind.take()
        {
            viewer.audio_muted = rewind.saved_audio_muted;
            viewer.pill_active_at = Instant::now();
            viewer.pill_dimmed = false;
            exited = true;
        }
        if exited {
            self.sync_session_audio_mute();
            self.sync_native_video_layer(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn rewind_step_seconds(&mut self, delta_secs: i64, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(rewind) = viewer.rewind.as_mut()
        {
            rewind.step_seconds(delta_secs);
            cx.notify();
        }
    }

    pub(crate) fn rewind_toggle_playing(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(rewind) = viewer.rewind.as_mut()
        {
            rewind.toggle_playing();
            cx.notify();
        }
    }

    pub(crate) fn begin_rewind_scrub(
        &mut self,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(rewind) = viewer.rewind.as_mut()
        {
            rewind.scrub_dragging = true;
        }
        self.rewind_seek_to_pointer(pos, cx);
    }

    pub(crate) fn rewind_seek_to_pointer(
        &mut self,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(bounds) = viewer.replay_scrub_bounds.get()
            && let Some(rewind) = viewer.rewind.as_mut()
        {
            let width = f32::from(bounds.size.width).max(1.0);
            let frac = (f32::from(pos.x - bounds.origin.x) / width).clamp(0.0, 1.0);
            rewind.seek_to_fraction(frac);
            cx.notify();
        }
    }

    pub(crate) fn finish_rewind_scrub(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_viewer_mut()
            && let Some(rewind) = viewer.rewind.as_mut()
            && rewind.scrub_dragging
        {
            rewind.scrub_dragging = false;
            cx.notify();
        }
    }

    pub(crate) fn reveal_saved_replay_clip(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .active_viewer()
            .and_then(|v| v.replay_saved_toast.as_ref())
            .map(|t| t.path.clone())
        else {
            return;
        };
        if let Err(err) = crate::replay_dvr::reveal_clip_in_folder(&path)
            && let Some(viewer) = self.active_viewer_mut()
        {
            viewer.transfer_notice = Some((format!("{err:#}"), true, false, Instant::now()));
            cx.notify();
        }
    }

    pub(crate) fn dismiss_saved_replay_toast(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = self.active_viewer_mut()
            && viewer.replay_saved_toast.take().is_some()
        {
            cx.notify();
        }
    }

    fn reconnect_active_session_with_preferences(
        &mut self,
        next_resolution: Option<ViewerResolution>,
        next_fps_cap: Option<Option<u16>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ActiveTab::Session(tab_id) = self.active_tab else {
            return;
        };
        let Some(index) = self.sessions.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        if self.sessions[index].closed_notice.is_some() {
            return;
        }
        let mut next_reconnect = self.sessions[index].reconnect.clone();
        if !update_reconnect_params(&mut next_reconnect, next_resolution, next_fps_cap) {
            return;
        }
        let pairing = match Pairing::parse(&next_reconnect.pairing_code) {
            Ok(pairing) => pairing,
            Err(err) => {
                self.sessions[index].viewer.transfer_notice =
                    Some((format!("{err:#}"), true, false, Instant::now()));
                cx.notify();
                return;
            }
        };

        let audio_muted = self.sessions[index].viewer.audio_muted;
        let active_bitrate_mbps = self.sessions[index].viewer.active_bitrate_mbps;
        let frame_pacing = self.sessions[index].viewer.frame_pacing;
        let stats_section_open = self.sessions[index].viewer.stats_section_open;
        let stats_hud_open = self.sessions[index].viewer.stats_hud_open;
        let quality_expanded = self.sessions[index].viewer.quality_expanded;
        let replay_expanded = self.sessions[index].viewer.replay_expanded;
        let sessions_expanded = self.sessions[index].viewer.sessions_expanded;
        let menu_dock = self.sessions[index].viewer.menu_dock;
        let paused_by_user = self.sessions[index].viewer.paused_by_user;
        let host_cursor_mode = self.sessions[index].viewer.host_cursor_mode;
        let static_full_color_enabled = self.sessions[index].viewer.static_full_color_enabled;
        let control_bar_hidden = self.sessions[index].viewer.control_bar_hidden;
        let pill_active_at = self.sessions[index].viewer.pill_active_at;
        let remote_privacy_screen = self.sessions[index].viewer.remote_privacy_screen;
        let auto_control = !paused_by_user
            && (self.sessions[index].viewer.controlling
                || self.sessions[index].viewer.auto_control_armed
                || self.sessions[index].viewer.blur_suspended);

        self.release_active_input();

        // Remove and drop the old viewer connection first so the host finishes tearing down the
        // previous broadcast and renegotiates the newly requested resolution / max FPS cleanly.
        let old_tab = self.sessions.remove(index);
        let SessionTab {
            id,
            title,
            target_key,
            viewer: mut old_viewer,
            ..
        } = old_tab;
        if let Some(old_cursor) = old_viewer.remote_cursor_image.take() {
            release_custom_cursor(old_cursor, window, cx);
        }
        if let Some(old_overlay) = old_viewer.static_overlay.clear_active() {
            let _ = window.drop_image(old_overlay);
        }
        drop(old_viewer);
        thread::sleep(RECONNECT_SETTLE_DELAY);

        match self.start_viewer_session(
            &next_reconnect,
            pairing,
            active_bitrate_mbps,
            frame_pacing,
            audio_muted,
            window,
        ) {
            Ok(mut viewer) => {
                viewer.auto_control_armed = auto_control;
                viewer.paused_by_user = paused_by_user;
                viewer.host_cursor_mode = host_cursor_mode;
                viewer.static_full_color_enabled = static_full_color_enabled;
                viewer.remote_privacy_screen = remote_privacy_screen;
                viewer.stats_section_open = stats_section_open;
                viewer.stats_hud_open = stats_hud_open;
                viewer.quality_expanded = quality_expanded;
                viewer.replay_expanded = replay_expanded;
                viewer.sessions_expanded = sessions_expanded;
                viewer.menu_dock = menu_dock;
                viewer.control_bar_hidden = control_bar_hidden;
                viewer.pill_active_at = pill_active_at;
                self.sessions.insert(
                    index,
                    SessionTab {
                        id,
                        title,
                        target_key,
                        reconnect: next_reconnect,
                        viewer,
                        reconnecting: None,
                        closed_notice: None,
                    },
                );
                self.active_tab = ActiveTab::Session(id);
                self.last_clipboard_hash = None;
                self.sync_session_audio_mute();
            }
            Err(err) => {
                self.status = Some((format!("{err:#}"), true));
                self.active_tab = ActiveTab::Home;
            }
        }
        self.sync_native_video_layer(window, cx);
        cx.notify();
    }

    pub(crate) fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_address = self.address.read(cx).value().to_string();
        let raw_code = self.code.read(cx).value().to_string();
        let result: Result<u64> = (|| {
            let address = network::endpoint(&raw_address)?;
            let pairing = Pairing::parse(&raw_code)?;
            let title = self
                .discovered
                .iter()
                .find(|host| host.address == address)
                .map(|host| host.host_name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| address.ip().to_string());
            let target_key = session_target_key(address, &raw_code);
            self.open_or_focus_session(title, target_key, address, raw_code, pairing, window, cx)
        })();
        match result {
            Ok(_) => {
                self.status = None;
            }
            Err(err) => self.status = Some((format!("{err:#}"), true)),
        }
        cx.notify();
    }

    pub(crate) fn connect_to_account_device(
        &mut self,
        device: &DeviceRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result: Result<u64> = (|| {
            let target = parse_device_connect_target(device)?;
            let title = if device.name.trim().is_empty() {
                if target.address.port() == 0 {
                    device.device_id.clone()
                } else {
                    target.address.ip().to_string()
                }
            } else {
                device.name.trim().to_string()
            };
            let raw_code = device.pairing_code.as_deref().unwrap_or("");
            let target_key = if target.address.port() == 0 {
                format!("iroh:{}", device.device_id)
            } else {
                session_target_key(target.address, raw_code)
            };
            let relay_fallback =
                self.account
                    .runtime
                    .auth_credentials()
                    .map(|(server_url, token)| viewer::RelayFallbackContext {
                        server_url,
                        token,
                        device_id: device.device_id.clone(),
                        iroh_endpoint_id: device.iroh_endpoint_id.clone(),
                        iroh_relay_url: device.iroh_relay_url.clone(),
                        iroh_direct_addrs: device.iroh_direct_addrs.clone(),
                    });
            let is_owned = !device.access_role.eq_ignore_ascii_case("shared")
                && device.owner_username.is_none();
            let remote_control_device_id =
                (is_owned && relay_fallback.is_some()).then(|| device.device_id.clone());
            self.open_or_focus_session_with_relay(
                title,
                target_key,
                target.address,
                raw_code.to_string(),
                target.pairing,
                relay_fallback,
                remote_control_device_id,
                window,
                cx,
            )
        })();
        match result {
            Ok(_) => {
                self.account.selection = AccountSelection::None;
                self.status = None;
            }
            Err(err) => self.status = Some((format!("{err:#}"), true)),
        }
        cx.notify();
    }

    pub(crate) fn start_sidecar_for_account_device(
        &mut self,
        device: &DeviceRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let spec = self
            .sidecar_resolution_mode
            .resolve_spec(self.sidecar_placement);
        self.connect_to_account_device(device, window, cx);
        if self.status.is_none()
            && let Some(tab) = self.active_session_mut()
        {
            tab.viewer.sidecar = Some(crate::sidecar::SidecarSessionState::new(spec, true));
            if tab.viewer.was_established && tab.viewer.can_control {
                tab.viewer
                    .connection
                    .send_kvm(remoters_core::KvmControlMessage::SidecarRequest(spec));
                if let Some(sc) = tab.viewer.sidecar.as_mut() {
                    sc.request_sent = true;
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn start_sidecar_from_connect(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let spec = self
            .sidecar_resolution_mode
            .resolve_spec(self.sidecar_placement);
        self.connect(window, cx);
        if self.status.is_none()
            && let Some(tab) = self.active_session_mut()
        {
            tab.viewer.sidecar = Some(crate::sidecar::SidecarSessionState::new(spec, true));
            if tab.viewer.was_established && tab.viewer.can_control {
                tab.viewer
                    .connection
                    .send_kvm(remoters_core::KvmControlMessage::SidecarRequest(spec));
                if let Some(sc) = tab.viewer.sidecar.as_mut() {
                    sc.request_sent = true;
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn start_sidecar_for_candidate(
        &mut self,
        candidate_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(device) = self
            .account
            .devices
            .iter()
            .find(|d| d.device_id == candidate_id)
            .cloned()
        {
            self.start_sidecar_for_account_device(&device, window, cx);
            return;
        }
        if let Some(addr) = candidate_id.strip_prefix("lan:") {
            let addr_owned = addr.to_owned();
            self.address.update(cx, |input, cx| {
                input.set_value(addr_owned, window, cx);
            });
            let code_empty = self.code.read(cx).value().trim().is_empty();
            if code_empty {
                self.role = Role::Connect;
                self.status = Some((i18n::tr().pairing_code_placeholder.into(), true));
                cx.notify();
                return;
            }
            self.start_sidecar_from_connect(window, cx);
        }
    }

    fn collect_kvm_peer_endpoints(&self) -> Vec<crate::soft_kvm::KvmPeerEndpoint> {
        let mut endpoints = Vec::new();
        for cfg in &self.kvm_topology.edges {
            if !cfg.enabled {
                continue;
            }
            let Ok(address) = network::endpoint(&cfg.peer_address) else {
                continue;
            };
            let pairing_code = self
                .account
                .devices
                .iter()
                .find(|d| d.device_id == cfg.peer_id)
                .and_then(|d| d.pairing_code.clone())
                .filter(|c| !c.trim().is_empty());
            if let Some(pairing_code) = pairing_code {
                endpoints.push(crate::soft_kvm::KvmPeerEndpoint {
                    config: cfg.clone(),
                    address,
                    pairing_code,
                });
            }
        }
        endpoints
    }

    fn persist_and_sync_kvm_topology(&mut self) {
        let _ = crate::soft_kvm::save_topology(&self.kvm_topology);
        if self.soft_kvm.is_enabled() {
            let endpoints = self.collect_kvm_peer_endpoints();
            self.soft_kvm
                .update_topology(self.kvm_topology.clone(), endpoints);
        }
    }

    pub(crate) fn toggle_soft_kvm_enabled(&mut self, cx: &mut Context<Self>) {
        let next = !self.soft_kvm.is_enabled();
        let endpoints = if next {
            self.collect_kvm_peer_endpoints()
        } else {
            Vec::new()
        };
        self.soft_kvm
            .set_enabled(next, self.kvm_topology.clone(), endpoints);
        cx.notify();
    }

    pub(crate) fn assign_kvm_edge(
        &mut self,
        config: remoters_core::KvmPeerEdgeConfig,
        cx: &mut Context<Self>,
    ) {
        self.kvm_topology.set_edge(config);
        self.kvm_selected_edge = None;
        self.persist_and_sync_kvm_topology();
        cx.notify();
    }

    pub(crate) fn clear_kvm_edge(
        &mut self,
        edge: remoters_core::ScreenEdge,
        cx: &mut Context<Self>,
    ) {
        if self.kvm_topology.clear_edge(edge) {
            self.persist_and_sync_kvm_topology();
        }
        if self.kvm_selected_edge == Some(edge) {
            self.kvm_selected_edge = None;
        }
        cx.notify();
    }

    pub(crate) fn set_kvm_edge_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.kvm_topology.edge_lock_enabled != locked {
            self.kvm_topology.edge_lock_enabled = locked;
            if locked {
                self.soft_kvm.force_return_local();
            }
            self.persist_and_sync_kvm_topology();
            cx.notify();
        }
    }

    pub(crate) fn set_kvm_fullscreen_guard(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.kvm_topology.fullscreen_guard != enabled {
            self.kvm_topology.fullscreen_guard = enabled;
            self.persist_and_sync_kvm_topology();
            cx.notify();
        }
    }

    pub(crate) fn handle_kvm_edge_lock_keydown(
        &mut self,
        key: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_edge_lock_hotkey = if cfg!(target_os = "macos") {
            key.modifiers.platform
                && key.modifiers.shift
                && !key.modifiers.control
                && !key.modifiers.alt
                && key.key.eq_ignore_ascii_case("l")
        } else {
            key.modifiers.control
                && key.modifiers.alt
                && !key.modifiers.shift
                && !key.modifiers.platform
                && key.key.eq_ignore_ascii_case("l")
        };
        if !is_edge_lock_hotkey {
            return false;
        }
        let next = !self.kvm_topology.edge_lock_enabled;
        self.set_kvm_edge_lock(next, cx);
        true
    }

    pub(crate) fn release_active_input(&mut self) {
        let active_id = match self.active_tab {
            ActiveTab::Home => None,
            ActiveTab::Session(id) => Some(id),
        };
        if let Some(id) = active_id
            && let Some(tab) = self.sessions.iter_mut().find(|t| t.id == id)
        {
            if tab.viewer.controlling
                || !self.pressed_buttons.is_empty()
                || self.modifiers.iter().any(|down| *down)
            {
                let _ = tab.viewer.connection.input(Input::Release);
            }
            tab.viewer.controlling = false;
            tab.viewer.session_menu_open = false;
            tab.viewer.menu_drag = None;
            tab.viewer.pill_hovered = false;
        }
        self.pressed_buttons.clear();
        self.modifiers = [false; 4];
        self.platform_chord_keys.clear();
        self.last_sent_move = None;
        self.screen_bounds.set(None);
    }

    pub(crate) fn sync_session_audio_mute(&self) {
        for tab in &self.sessions {
            let muted = effective_audio_muted(
                tab.id,
                tab.viewer.audio_muted,
                tab.closed_notice.is_some()
                    || tab.reconnecting.is_some()
                    || tab.viewer.rewind.is_some(),
                self.active_tab,
            );
            tab.viewer.connection.set_audio_muted(muted);
        }
    }

    pub(crate) fn toggle_remote_privacy_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((server_url, token)) = self.account.runtime.auth_credentials() else {
            return;
        };
        let mut refocus = false;
        let wake = self.wake.clone();
        if let Some(tab) = self.active_session_mut()
            && tab.closed_notice.is_none()
            && tab.reconnecting.is_none()
            && tab.viewer.can_control
            && !tab.viewer.remote_privacy_busy
            && let Some(device_id) = tab.reconnect.remote_control_device_id.clone()
        {
            let next = !tab.viewer.remote_privacy_screen;
            tab.viewer.remote_privacy_busy = true;
            tab.viewer.pill_active_at = Instant::now();
            tab.viewer.pill_dimmed = false;
            refocus = tab.viewer.controlling;
            let (tx, rx) = channel();
            tab.viewer.remote_privacy_rx = Some(rx);
            let _ = thread::Builder::new()
                .name("remote-privacy-cmd".into())
                .spawn(move || {
                    let result = (|| -> Result<bool> {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?;
                        rt.block_on(async move {
                            let client = remoters_core::account::AccountClient::new(&server_url)?;
                            let resp = client
                                .send_device_command(
                                    &token,
                                    &device_id,
                                    &remoters_core::account::ServerToHostCommand::SetPrivacyScreen {
                                        enabled: next,
                                    },
                                )
                                .await?;
                            if !resp.ok {
                                anyhow::bail!(
                                    "{}",
                                    resp.message.unwrap_or_else(|| {
                                        "Remote host rejected privacy screen toggle.".to_owned()
                                    })
                                );
                            }
                            Ok(resp.snapshot.map(|s| s.privacy_screen).unwrap_or(next))
                        })
                    })()
                    .map_err(|err| format!("{err:#}"));
                    let _ = tx.send(result);
                    wake.notify_one();
                });
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    fn fetch_remote_privacy_screen(
        &self,
        device_id: String,
    ) -> Option<std::sync::mpsc::Receiver<Result<bool, String>>> {
        let (server_url, token) = self.account.runtime.auth_credentials()?;
        let wake = self.wake.clone();
        let (tx, rx) = channel();
        let _ = thread::Builder::new()
            .name("remote-privacy-sync".into())
            .spawn(move || {
                let result = (|| -> Result<bool> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    rt.block_on(async move {
                        let client = remoters_core::account::AccountClient::new(&server_url)?;
                        let resp = client
                            .send_device_command(
                                &token,
                                &device_id,
                                &remoters_core::account::ServerToHostCommand::GetSnapshot,
                            )
                            .await?;
                        if let Some(snapshot) = resp.snapshot {
                            Ok(snapshot.privacy_screen)
                        } else {
                            anyhow::bail!("No snapshot returned");
                        }
                    })
                })()
                .map_err(|err| format!("{err:#}"));
                let _ = tx.send(result);
                wake.notify_one();
            });
        Some(rx)
    }

    pub(crate) fn process_due_reconnects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let now = Instant::now();
        let due_ids: Vec<u64> = self
            .sessions
            .iter()
            .filter_map(|tab| {
                let state = tab.reconnecting.as_ref()?;
                if !state.dialing && state.next_retry_at.is_some_and(|at| now >= at) {
                    Some(tab.id)
                } else {
                    None
                }
            })
            .collect();
        let mut changed = false;
        for tab_id in due_ids {
            if self.dial_reconnect_attempt(tab_id, window, cx) {
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn retry_reconnect_now(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dial_reconnect_attempt(tab_id, window, cx) {
            cx.notify();
        }
    }

    pub(crate) fn cancel_session_reconnect(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id) {
            tab.reconnecting = None;
        }
        self.close_session_tab(tab_id, window, cx);
    }

    fn dial_reconnect_attempt(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.sessions.iter().position(|tab| tab.id == tab_id) else {
            return false;
        };
        let Some(mut state) = self.sessions[index].reconnecting.clone() else {
            return false;
        };
        let reconnect = self.sessions[index].reconnect.clone();
        let pairing = match Pairing::parse(&reconnect.pairing_code) {
            Ok(pairing) => pairing,
            Err(err) => {
                self.sessions[index].reconnecting = None;
                self.sessions[index].closed_notice = Some((format!("{err:#}"), true));
                self.sync_session_audio_mute();
                self.sync_native_video_layer(window, cx);
                return true;
            }
        };

        let audio_muted = self.sessions[index].viewer.audio_muted;
        let active_bitrate_mbps = self.sessions[index].viewer.active_bitrate_mbps;
        let frame_pacing = self.sessions[index].viewer.frame_pacing;
        let stats_section_open = self.sessions[index].viewer.stats_section_open;
        let stats_hud_open = self.sessions[index].viewer.stats_hud_open;
        let quality_expanded = self.sessions[index].viewer.quality_expanded;
        let replay_expanded = self.sessions[index].viewer.replay_expanded;
        let sessions_expanded = self.sessions[index].viewer.sessions_expanded;
        let displays_expanded = self.sessions[index].viewer.displays_expanded;
        let menu_dock = self.sessions[index].viewer.menu_dock;
        let paused_by_user = self.sessions[index].viewer.paused_by_user;
        let host_cursor_mode = self.sessions[index].viewer.host_cursor_mode;
        let static_full_color_enabled = self.sessions[index].viewer.static_full_color_enabled;
        let remote_privacy_screen = self.sessions[index].viewer.remote_privacy_screen;
        let control_bar_hidden = self.sessions[index].viewer.control_bar_hidden;
        let pill_active_at = self.sessions[index].viewer.pill_active_at;
        let auto_control = !paused_by_user;

        match self.start_viewer_session(
            &reconnect,
            pairing,
            active_bitrate_mbps,
            frame_pacing,
            audio_muted,
            window,
        ) {
            Ok(mut viewer) => {
                viewer.was_established = true;
                viewer.auto_control_armed = auto_control;
                viewer.paused_by_user = paused_by_user;
                viewer.host_cursor_mode = host_cursor_mode;
                viewer.static_full_color_enabled = static_full_color_enabled;
                viewer.remote_privacy_screen = remote_privacy_screen;
                viewer.stats_section_open = stats_section_open;
                viewer.stats_hud_open = stats_hud_open;
                viewer.quality_expanded = quality_expanded;
                viewer.replay_expanded = replay_expanded;
                viewer.sessions_expanded = sessions_expanded;
                viewer.displays_expanded = displays_expanded;
                viewer.menu_dock = menu_dock;
                viewer.control_bar_hidden = control_bar_hidden;
                viewer.pill_active_at = pill_active_at;
                if let Some(old_cursor) = self.sessions[index].viewer.remote_cursor_image.take() {
                    release_custom_cursor(old_cursor, window, cx);
                }
                if let Some(old_overlay) = self.sessions[index].viewer.static_overlay.clear_active()
                {
                    let _ = window.drop_image(old_overlay);
                }
                self.sessions[index].viewer = viewer;
                state.dialing = true;
                state.next_retry_at = None;
                self.sessions[index].reconnecting = Some(state);
                self.sync_session_audio_mute();
                self.sync_native_video_layer(window, cx);
                true
            }
            Err(err) => {
                let msg = format!("{err:#}");
                if should_auto_reconnect_on_close(true, true, Some(&msg))
                    && state.attempt < state.max_attempts
                {
                    let next_attempt = state.attempt + 1;
                    let delay = auto_reconnect_delay_for_attempt(next_attempt);
                    self.sessions[index].reconnecting = Some(SessionReconnectState {
                        attempt: next_attempt,
                        max_attempts: state.max_attempts,
                        next_retry_at: Some(Instant::now() + delay),
                        last_error: msg,
                        dialing: false,
                    });
                    self.schedule_reconnect_wake(delay, cx);
                } else {
                    self.sessions[index].reconnecting = None;
                    self.sessions[index].closed_notice = Some((msg, true));
                    self.sync_session_audio_mute();
                    self.sync_native_video_layer(window, cx);
                }
                true
            }
        }
    }

    fn schedule_reconnect_wake(&self, delay: Duration, cx: &mut Context<Self>) {
        let wake = self.wake.clone();
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(delay).await;
            wake.notify_one();
        })
        .detach();
    }

    #[allow(dead_code)]
    pub(crate) fn set_static_full_color_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut refocus = false;
        let mut dropped = None;
        if let Some(viewer) = self.active_viewer_mut() {
            if viewer.static_full_color_enabled == enabled {
                return;
            }
            viewer.static_full_color_enabled = enabled;
            if !enabled {
                dropped = viewer.static_overlay.clear_active();
            }
            viewer.pill_active_at = Instant::now();
            viewer.pill_dimmed = false;
            refocus = viewer.controlling;
        }
        if let Some(old_overlay) = dropped {
            let _ = window.drop_image(old_overlay);
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    pub(crate) fn toggle_active_mic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut refocus = false;
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.pill_active_at = Instant::now();
            viewer.pill_dimmed = false;
            refocus = viewer.controlling;
            if !viewer.can_control {
                viewer.mic_enabled = false;
                viewer.transfer_notice = Some((
                    i18n::tr().mic_view_only_disabled.into(),
                    true,
                    false,
                    Instant::now(),
                ));
            } else {
                let next = !viewer.mic_enabled;
                if !next {
                    viewer.mic_enabled = false;
                }
                viewer.connection.set_mic_enabled(next);
            }
        }
        if refocus {
            window.focus(&self.remote_focus);
        }
        cx.notify();
    }

    pub(crate) fn ensure_device_preview(
        &mut self,
        key: &str,
        address: Option<&str>,
        pairing_code: Option<&str>,
        force: bool,
    ) {
        if self
            .previews
            .ensure_remote_preview(key, address, pairing_code, force, &self.wake)
        {
            // Async fetch spawned; wake will drive poll() on completion.
        }
    }

    fn capture_session_preview(&mut self, tab_id: u64, window: &mut Window) {
        let Some(tab) = self.sessions.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let Some(frame) = tab.viewer.frame.as_ref() else {
            return;
        };
        let Some((png_bytes, image, width, height)) = crate::preview::snapshot_video_frame(frame)
        else {
            return;
        };
        let target_key = tab.target_key.clone();
        let addr_str = tab.reconnect.address.to_string();
        let matching_device_id = self
            .account
            .devices
            .iter()
            .find(|dev| {
                dev.host_address
                    .as_deref()
                    .and_then(|raw| remoters_core::network::endpoint(raw).ok())
                    .is_some_and(|addr| addr.to_string() == addr_str)
            })
            .map(|dev| dev.device_id.clone());

        let mut replaced = Vec::new();
        self.previews.store_snapshot(
            &target_key,
            &png_bytes,
            image.clone(),
            width,
            height,
            &mut replaced,
        );
        self.previews.store_snapshot(
            &addr_str,
            &png_bytes,
            image.clone(),
            width,
            height,
            &mut replaced,
        );
        if let Some(device_id) = matching_device_id {
            self.previews.store_snapshot(
                &device_id,
                &png_bytes,
                image,
                width,
                height,
                &mut replaced,
            );
        }
        for old in replaced {
            let _ = window.drop_image(old);
        }
    }

    pub(crate) fn activate_tab(
        &mut self,
        next: ActiveTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == next {
            return;
        }
        if let ActiveTab::Session(prev_id) = self.active_tab {
            self.capture_session_preview(prev_id, window);
        }
        self.release_active_input();
        self.active_tab = next;
        self.last_clipboard_hash = None;
        let mut should_sync_clipboard = false;
        if let ActiveTab::Session(id) = next {
            if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == id) {
                tab.viewer.telemetry = tab.viewer.connection.telemetry();
                should_sync_clipboard = tab.closed_notice.is_none()
                    && tab.reconnecting.is_none()
                    && tab.viewer.can_control;
                if tab.closed_notice.is_none()
                    && tab.reconnecting.is_none()
                    && tab.viewer.frame.is_some()
                    && tab.viewer.can_control
                    && !tab.viewer.paused_by_user
                    && window.is_window_active()
                {
                    tab.viewer.controlling = true;
                    tab.viewer.auto_control_armed = false;
                    tab.viewer.blur_suspended = false;
                    window.focus(&self.remote_focus);
                }
            }
        } else {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        if should_sync_clipboard {
            self.sync_clipboard(cx);
        }
        self.sync_session_audio_mute();
        self.sync_native_video_layer(window, cx);
        cx.notify();
    }

    pub(crate) fn open_new_session_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab(ActiveTab::Home, window, cx);
        self.role = Role::Connect;
        self.account.selection = AccountSelection::None;
        self.account.pending_remove_device_id = None;
        self.status = None;
        cx.notify();
    }

    pub(crate) fn close_session_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.sessions.iter().position(|tab| tab.id == id) else {
            return;
        };
        let closing_active = self.active_tab == ActiveTab::Session(id);
        self.capture_session_preview(id, window);
        if closing_active {
            self.release_active_input();
        }
        let ids: Vec<u64> = self.sessions.iter().map(|tab| tab.id).collect();
        let next_tab = next_active_tab_after_close(&ids, index, self.active_tab);
        self.close_coherence_windows_for_tab(id, cx);
        let mut removed = self.sessions.remove(index);
        if let Some(old_cursor) = removed.viewer.remote_cursor_image.take() {
            release_custom_cursor(old_cursor, window, cx);
        }
        if let Some(old_overlay) = removed.viewer.static_overlay.clear_active() {
            let _ = window.drop_image(old_overlay);
        }
        self.active_tab = next_tab;
        if closing_active {
            self.last_clipboard_hash = None;
            let mut should_sync_clipboard = false;
            if let ActiveTab::Session(next_id) = next_tab {
                if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == next_id) {
                    tab.viewer.telemetry = tab.viewer.connection.telemetry();
                    should_sync_clipboard = tab.closed_notice.is_none()
                        && tab.reconnecting.is_none()
                        && tab.viewer.can_control;
                    if tab.closed_notice.is_none()
                        && tab.reconnecting.is_none()
                        && tab.viewer.frame.is_some()
                        && tab.viewer.can_control
                        && !tab.viewer.paused_by_user
                        && window.is_window_active()
                    {
                        tab.viewer.controlling = true;
                        tab.viewer.auto_control_armed = false;
                        tab.viewer.blur_suspended = false;
                        window.focus(&self.remote_focus);
                    }
                }
            } else {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            }
            if should_sync_clipboard {
                self.sync_clipboard(cx);
            }
        }
        self.sync_session_audio_mute();
        self.sync_native_video_layer(window, cx);
        cx.notify();
    }

    pub(crate) fn close_active_session_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let ActiveTab::Session(id) = self.active_tab {
            self.close_session_tab(id, window, cx);
        }
    }

    fn should_suppress_idle_heartbeat(&self) -> bool {
        resolve_suppress_idle_heartbeat(self.is_ipc_managed(), self.service_status)
    }

    pub(crate) fn sync_account_sharing(&self) {
        let (snapshot, webrtc_submitter) = match &self.sharing {
            Some(sharing) if !self.is_ipc_managed() => {
                let iroh = sharing.host.iroh_info();
                (
                    LocalSharingSnapshot {
                        sharing: true,
                        bind_address: Some(sharing.host.address),
                        pairing_code: Some(sharing.host.code.clone()),
                        view_only: self.view_only,
                        display_label: sharing.display_summary.clone(),
                        suppress_heartbeat: false,
                        privacy_screen: self.privacy_screen,
                        viewer_count: sharing.peers.len() as u32,
                        service_mode: Some("desktop".to_owned()),
                        encoder: None,
                        iroh_endpoint_id: iroh.as_ref().map(|i| i.endpoint_id.clone()),
                        iroh_relay_url: iroh.as_ref().and_then(|i| i.relay_url.clone()),
                        iroh_direct_addrs: iroh.map(|i| i.direct_addrs).unwrap_or_default(),
                    },
                    Some(sharing.host.webrtc_offer_submitter()),
                )
            }
            _ => (
                LocalSharingSnapshot {
                    suppress_heartbeat: self.should_suppress_idle_heartbeat(),
                    service_mode: Some("desktop".to_owned()),
                    ..Default::default()
                },
                None,
            ),
        };
        self.local_webrtc_offer_slot.set(webrtc_submitter);
        *self
            .local_control_sharing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.clone();
        self.account.sync_sharing(snapshot);
    }

    pub(crate) fn pending_approvals(&self) -> Vec<crate::host_service::PendingApprovalRequest> {
        let now_ms = crate::host_service::unix_now_ms();
        let mut list: Vec<crate::host_service::PendingApprovalRequest> =
            if let Some(ipc) = self.service_ipc.as_ref() {
                ipc.snapshot
                    .pending_approvals
                    .iter()
                    .filter(|req| !req.is_expired_at(now_ms))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
        for local in self.local_approvals.pending_requests() {
            if !local.is_expired_at(now_ms)
                && !list
                    .iter()
                    .any(|existing| existing.request_id == local.request_id)
            {
                list.push(local);
            }
        }
        list
    }

    pub(crate) fn has_pending_approvals(&self) -> bool {
        !self.pending_approvals().is_empty()
    }

    pub(crate) fn active_pending_approval(
        &self,
    ) -> Option<crate::host_service::PendingApprovalRequest> {
        self.pending_approvals().into_iter().next()
    }

    pub(crate) fn is_approval_responding(&self, request_id: &str) -> bool {
        self.approval_responding_ids.contains(request_id)
    }

    pub(crate) fn respond_to_approval(
        &mut self,
        request_id: String,
        approved: bool,
        view_only: bool,
        cx: &mut Context<Self>,
    ) {
        if self.approval_responding_ids.contains(&request_id) {
            return;
        }
        let s = i18n::tr();
        let notice_msg = if !approved {
            s.approval_denied.to_owned()
        } else if view_only {
            s.approval_approved_view_only.to_owned()
        } else {
            s.approval_approved_control.to_owned()
        };

        let is_ipc_request = self.service_ipc.as_ref().is_some_and(|ipc| {
            ipc.snapshot
                .pending_approvals
                .iter()
                .any(|req| req.request_id == request_id)
        });

        if is_ipc_request {
            self.approval_responding_ids.insert(request_id.clone());
            let req_id_for_ipc = request_id.clone();
            self.spawn_service_ipc_command(cx, move |client| {
                match client.respond_approval(req_id_for_ipc, approved, view_only) {
                    Ok(snapshot) => (Some(snapshot), Some((notice_msg, false)), false),
                    Err(err) => (None, Some((format!("{err:#}"), true)), true),
                }
            });
            return;
        }

        match self
            .local_approvals
            .respond(&request_id, approved, view_only)
        {
            Ok((_req, resolution)) => {
                if resolution.approved && resolution.view_only {
                    self.view_only = true;
                    if let Some(sharing) = self.sharing.as_ref() {
                        sharing.host.set_view_only(true);
                    }
                    self.sync_account_sharing();
                }
                self.approval_seen_ids.remove(&request_id);
                self.approval_responding_ids.remove(&request_id);
                self.status = Some((notice_msg, false));
            }
            Err(err) => {
                self.approval_seen_ids.remove(&request_id);
                self.approval_responding_ids.remove(&request_id);
                self.status = Some((err, true));
            }
        }
        cx.notify();
    }

    fn sync_pending_approval_attention(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let current = self.pending_approvals();
        let current_ids: HashSet<&str> = current.iter().map(|r| r.request_id.as_str()).collect();
        self.approval_seen_ids
            .retain(|id| current_ids.contains(id.as_str()));
        self.approval_responding_ids
            .retain(|id| current_ids.contains(id.as_str()));

        let mut newly_arrived = false;
        for req in &current {
            if self.approval_seen_ids.insert(req.request_id.clone()) {
                newly_arrived = true;
            }
        }
        let next_countdown = current
            .first()
            .map(|req| req.remaining_secs_at(crate::host_service::unix_now_ms()));
        let countdown_changed = next_countdown != self.approval_last_countdown_sec;
        self.approval_last_countdown_sec = next_countdown;

        if newly_arrived {
            window.focus(&self.approval_focus);
            if !window.is_window_active() {
                crate::tray::show_main_window(window, cx);
            }
        }
        newly_arrived || countdown_changed
    }

    pub(crate) fn sync_tray(&mut self) {
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let (sharing, peers) = resolve_tray_sharing_state(
            self.sharing.as_ref().map(|s| s.peers.len()),
            self.service_ipc.as_ref().map(|s| &s.snapshot),
        );
        let snapshot = crate::tray::TraySnapshot::build(sharing, peers);
        if self.last_tray_snapshot.as_ref() != Some(&snapshot) {
            tray.update(&snapshot);
            self.last_tray_snapshot = Some(snapshot);
        }
    }

    pub(crate) fn stop_sharing(&mut self, cx: &mut Context<Self>) {
        if self.fixture_share_invite.take().is_some() {
            self.reveal = false;
            self.status = Some((i18n::tr().sharing_stopped.into(), false));
            cx.notify();
            return;
        }
        if self.service_ipc.is_some() {
            self.reveal = false;
            self.last_clipboard_hash = None;
            let stopped_msg = i18n::tr().sharing_stopped.to_owned();
            self.spawn_service_ipc_command(cx, move |client| match client.stop_share() {
                Ok(snapshot) => (Some(snapshot), Some((stopped_msg, false)), false),
                Err(err) => (None, Some((format!("{err:#}"), true)), true),
            });
            return;
        }
        self.sharing = None;
        self.reveal = false;
        self.last_clipboard_hash = None;
        self.status = Some((i18n::tr().sharing_stopped.into(), false));
        self.sync_account_sharing();
        self.sync_tray();
        cx.notify();
    }

    pub(crate) fn trigger_service_poll(&mut self) {
        if self.service_poll_in_flight || self.service_busy {
            return;
        }
        self.service_poll_in_flight = true;
        let existing_client = self.service_ipc.as_ref().map(|s| s.client.clone());
        let preferred = self.preferred_ipc_endpoint.clone();
        let (tx, rx) = channel();
        self.service_poll_rx = Some(rx);
        let wake = self.wake.clone();
        let _ = thread::Builder::new()
            .name("service-ipc-poll".into())
            .spawn(move || {
                let platform_status = query_platform_service_status();
                let connected = if let Some(client) = existing_client {
                    if let Some(snapshot) = client.try_get_snapshot() {
                        Some((client, snapshot))
                    } else {
                        probe_ipc_service(preferred.as_ref())
                    }
                } else {
                    probe_ipc_service(preferred.as_ref())
                };
                let _ = tx.send(ServicePollUpdate {
                    platform_status,
                    connected,
                });
                wake.notify_one();
            });
    }

    fn spawn_service_ipc_command(
        &mut self,
        cx: &mut Context<Self>,
        op: impl FnOnce(
            HostServiceClient,
        ) -> (Option<HostServiceSnapshot>, Option<(String, bool)>, bool)
        + Send
        + 'static,
    ) {
        let Some(client) = self.service_ipc.as_ref().map(|s| s.client.clone()) else {
            return;
        };
        self.service_cmd_busy = true;
        let (tx, rx) = channel();
        self.service_cmd_rxs.push(rx);
        let wake = self.wake.clone();
        let _ = thread::Builder::new()
            .name("service-ipc-cmd".into())
            .spawn(move || {
                let (snapshot, notice, refresh_after) = op(client);
                let _ = tx.send(ServiceCommandOutcome {
                    snapshot,
                    notice,
                    refresh_after,
                });
                wake.notify_one();
            });
        cx.notify();
    }

    pub(crate) fn build_service_config(&self, cx: &Context<Self>) -> Result<ServiceConfig> {
        let t = i18n::tr();
        let port = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .map_err(|_| anyhow!("{}", t.err_invalid_port))?;
        ensure!(port > 0, "{}", t.err_invalid_port);
        let bind_ip = self
            .local_ip
            .read(cx)
            .selected_value()
            .map(|ip| ip.trim())
            .filter(|ip| !ip.is_empty())
            .unwrap_or("0.0.0.0");
        let display = match self.display.read(cx).selected_value().copied() {
            Some(DisplaySource::Primary) | Some(DisplaySource::Existing(_)) => "primary",
            _ => "virtual",
        };
        let account_server_input = self.account.server_url.read(cx).value().trim().to_owned();
        let account_server = if account_server_input.is_empty() {
            self.account.runtime.initial_server_url().to_owned()
        } else {
            account_server_input
        };
        let config_dir = self
            .service_ipc
            .as_ref()
            .and_then(|s| s.snapshot.config.config_dir.clone())
            .or_else(default_service_config_dir);
        let invite_file = self
            .service_ipc
            .as_ref()
            .and_then(|s| s.snapshot.config.invite_file.clone());
        Ok(ServiceConfig {
            bind: Some(format!("{bind_ip}:{port}")),
            display: Some(display.to_owned()),
            view_only: self.view_only,
            control_mode: Some(control_mode_str(self.host_control_mode).to_owned()),
            privacy_screen: self.privacy_screen,
            account_server: Some(account_server),
            invite_file,
            config_dir,
        })
    }

    fn spawn_service_action(
        &mut self,
        cx: &mut Context<Self>,
        action: impl FnOnce() -> ServiceActionResult + Send + 'static,
    ) {
        if self.service_busy {
            return;
        }
        self.service_busy = true;
        self.status = None;
        let (tx, rx) = channel();
        self.service_action_rx = Some(rx);
        let wake = self.wake.clone();
        let _ = thread::Builder::new()
            .name("service-platform-action".into())
            .spawn(move || {
                let _ = tx.send(action());
                wake.notify_one();
            });
        cx.notify();
    }

    pub(crate) fn install_background_service(&mut self, cx: &mut Context<Self>) {
        if self.service_busy {
            return;
        }
        let config = match self.build_service_config(cx) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.status = Some((format!("{err:#}"), true));
                cx.notify();
                return;
            }
        };
        self.spawn_service_action(cx, move || install_platform_service(&config));
    }

    pub(crate) fn uninstall_background_service(&mut self, cx: &mut Context<Self>) {
        self.spawn_service_action(cx, uninstall_platform_service);
    }

    pub(crate) fn apply_service_settings(&mut self, cx: &mut Context<Self>) {
        if self.service_ipc.is_none() || self.service_cmd_busy {
            return;
        }
        let config = match self.build_service_config(cx) {
            Ok(cfg) => cfg,
            Err(err) => {
                self.status = Some((format!("{err:#}"), true));
                cx.notify();
                return;
            }
        };
        let restart_if_sharing = self.is_sharing_active();
        let updated_msg = i18n::tr().service_settings_updated.to_owned();
        self.spawn_service_ipc_command(cx, move |client| {
            match client.update_config(config, restart_if_sharing) {
                Ok(snapshot) => (Some(snapshot), Some((updated_msg, false)), false),
                Err(err) => (None, Some((format!("{err:#}"), true)), true),
            }
        });
    }

    pub(crate) fn rotate_service_pairing_code(&mut self, cx: &mut Context<Self>) {
        if self.service_ipc.is_none() || self.service_cmd_busy {
            return;
        }
        let rotated_msg = i18n::tr().pairing_code_rotated.to_owned();
        self.spawn_service_ipc_command(cx, move |client| match client.rotate_pairing_code() {
            Ok(snapshot) => (Some(snapshot), Some((rotated_msg, false)), false),
            Err(err) => (None, Some((format!("{err:#}"), true)), true),
        });
    }

    pub(crate) fn send_service_privacy_screen(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.spawn_service_ipc_command(cx, move |client| {
            match client.set_privacy_screen(enabled) {
                Ok(snapshot) => (Some(snapshot), None, false),
                Err(err) => (None, Some((format!("{err:#}"), true)), true),
            }
        });
    }

    pub(crate) fn send_service_control_mode(
        &mut self,
        mode: HostControlMode,
        cx: &mut Context<Self>,
    ) {
        self.spawn_service_ipc_command(cx, move |client| match client.set_control_mode(mode) {
            Ok(snapshot) => (Some(snapshot), None, false),
            Err(err) => (None, Some((format!("{err:#}"), true)), true),
        });
    }

    pub(crate) fn disconnect_service_peer(
        &mut self,
        address: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.service_ipc.is_none() || self.service_cmd_busy {
            return;
        }
        let disconnected_msg = i18n::tr().peer_disconnected.to_owned();
        self.spawn_service_ipc_command(cx, move |client| match client.disconnect_peer(address) {
            Ok(snapshot) => (Some(snapshot), Some((disconnected_msg, false)), false),
            Err(err) => (None, Some((format!("{err:#}"), true)), true),
        });
    }

    pub(crate) fn disconnect_in_process_peer(&mut self, cx: &mut Context<Self>) {
        if self.sharing.is_none() {
            return;
        }
        self.sharing = None;
        self.last_clipboard_hash = None;
        self.share(cx);
        if self.sharing.is_some() {
            self.status = Some((i18n::tr().peer_disconnected.into(), false));
        }
        cx.notify();
    }

    pub(crate) fn sync_service_account(&mut self, cx: &mut Context<Self>) {
        if self.service_ipc.is_none() {
            return;
        }
        let storage = self.account.runtime.storage_snapshot();
        self.last_service_account_sync = Some((account_sync_fingerprint(&storage), Instant::now()));
        self.spawn_service_ipc_command(cx, move |client| match client.sync_account(storage) {
            Ok(snapshot) => (Some(snapshot), None, false),
            Err(_) => (None, None, true),
        });
    }

    pub(crate) fn apply_service_snapshot_to_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self.service_ipc.as_ref().map(|s| s.snapshot.clone()) else {
            return;
        };
        let config_changed = self.service_synced_config.as_ref() != Some(&snapshot.config);
        if snapshot.sharing || config_changed {
            self.privacy_screen = snapshot.privacy_screen;
            self.host_control_mode = snapshot.control_mode_enum();
            self.view_only = snapshot.view_only;
        }
        if !config_changed {
            return;
        }
        self.service_synced_config = Some(snapshot.config.clone());
        let (bind_ip, bind_port) = ServiceConfig::parse_bind_spec(snapshot.config.bind.as_deref());
        if let Some(port) = bind_port
            && port > 0
        {
            let port_text = port.to_string();
            if self.port.read(cx).value().trim() != port_text {
                self.port
                    .update(cx, |input, cx| input.set_value(port_text, window, cx));
            }
        }
        if let Some(ip) = bind_ip
            && !ip.is_unspecified()
        {
            let ip_text: gpui::SharedString = ip.to_string().into();
            self.local_ip.update(cx, |state, cx| {
                let items = local_addresses();
                if let Some(row) = items.iter().position(|candidate| *candidate == ip_text) {
                    state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
                }
            });
        }
        if let Some(display_pref) = snapshot.config.display.as_deref() {
            let target_source = match display_pref.trim() {
                "primary" => Some(DisplaySource::Primary),
                "virtual" => Some(DisplaySource::Virtual),
                _ => None,
            };
            if let Some(target_source) = target_source {
                self.display.update(cx, |state, cx| {
                    let choices = display::display_choices();
                    if let Some(row) = choices
                        .iter()
                        .position(|choice| choice.source == target_source)
                    {
                        state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
                    }
                });
            }
        }
    }

    pub(crate) fn share(&mut self, cx: &mut Context<Self>) {
        if self.service_ipc.is_none()
            && self.service_status.is_running()
            && let Some((client, snapshot)) =
                probe_ipc_service(self.preferred_ipc_endpoint.as_ref())
        {
            self.service_ipc = Some(ServiceIpcState { client, snapshot });
            self.sync_account_sharing();
        }
        if self.service_ipc.is_some() {
            let config = match self.build_service_config(cx) {
                Ok(cfg) => cfg,
                Err(err) => {
                    self.status = Some((format!("{err:#}"), true));
                    cx.notify();
                    return;
                }
            };
            self.status = None;
            self.spawn_service_ipc_command(cx, move |client| {
                match client.start_share(Some(config)) {
                    Ok(snapshot) => (Some(snapshot), None, false),
                    Err(err) => (None, Some((format!("{err:#}"), true)), true),
                }
            });
            return;
        }
        let view_only = self.view_only;
        let control_mode = self.host_control_mode;
        let privacy_screen = self.privacy_screen;
        let t = i18n::tr();
        let result: Result<Sharing> = (|| {
            let address: Ipv4Addr = self
                .local_ip
                .read(cx)
                .selected_value()
                .ok_or_else(|| anyhow!("{}", t.err_select_local_ip))?
                .parse()?;
            let port = self
                .port
                .read(cx)
                .value()
                .trim()
                .parse::<u16>()
                .map_err(|_| anyhow!("{}", t.err_invalid_port))?;
            ensure!(port > 0, "{}", t.err_invalid_port);
            platform::request_host_permissions(view_only)?;
            let source = self
                .display
                .read(cx)
                .selected_value()
                .copied()
                .context(t.err_select_display)?;
            let (target, virtual_display, display_summary) = match source {
                DisplaySource::Primary | DisplaySource::Existing(_) => {
                    #[cfg(target_os = "linux")]
                    if platform::wayland_portal::is_wayland_session() {
                        let (_, w, h, fps) = platform::linux::linux_primary_display_spec()
                            .unwrap_or_else(|| ("Main".to_owned(), 1920, 1080, 60));
                        let format = codec::virtual_format(w, h, fps)?;
                        let label = i18n::fmt_main_display_size(
                            u32::from(format.width),
                            u32::from(format.height),
                        );
                        (
                            HostDisplayTarget::Fixed {
                                display_id: 0,
                                format,
                            },
                            None,
                            label,
                        )
                    } else {
                        match display::open_existing(source).and_then(|monitor| {
                            let format = codec::desktop_format(&monitor, false)?;
                            let display_id = monitor.id()?;
                            Ok((monitor, format, display_id))
                        }) {
                            Ok((monitor, format, display_id)) => {
                                let label = match source {
                                    DisplaySource::Primary => i18n::fmt_main_display_size(
                                        u32::from(format.width),
                                        u32::from(format.height),
                                    ),
                                    DisplaySource::Existing(_) => format!(
                                        "{} · {} × {}",
                                        monitor.name().unwrap_or_else(|_| t.display.into()),
                                        format.width,
                                        format.height
                                    ),
                                    DisplaySource::Virtual => unreachable!(),
                                };
                                (HostDisplayTarget::Fixed { display_id, format }, None, label)
                            }
                            Err(error)
                                if matches!(source, DisplaySource::Primary)
                                    && display::virtual_display_supported().is_ok() =>
                            {
                                eprintln!(
                                    "Primary display unavailable ({error:#}); falling back to virtual display."
                                );
                                (
                                    HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                                    None,
                                    t.virtual_display_match_viewer.to_string(),
                                )
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        match display::open_existing(source).and_then(|monitor| {
                            let format = codec::desktop_format(&monitor, false)?;
                            let display_id = monitor.id()?;
                            Ok((monitor, format, display_id))
                        }) {
                            Ok((monitor, format, display_id)) => {
                                let label = match source {
                                    DisplaySource::Primary => i18n::fmt_main_display_size(
                                        u32::from(format.width),
                                        u32::from(format.height),
                                    ),
                                    DisplaySource::Existing(_) => format!(
                                        "{} · {} × {}",
                                        monitor.name().unwrap_or_else(|_| t.display.into()),
                                        format.width,
                                        format.height
                                    ),
                                    DisplaySource::Virtual => unreachable!(),
                                };
                                (HostDisplayTarget::Fixed { display_id, format }, None, label)
                            }
                            Err(error)
                                if matches!(source, DisplaySource::Primary)
                                    && display::virtual_display_supported().is_ok() =>
                            {
                                eprintln!(
                                    "Primary display unavailable ({error:#}); falling back to virtual display."
                                );
                                (
                                    HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                                    None,
                                    t.virtual_display_match_viewer.to_string(),
                                )
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
                DisplaySource::Virtual => {
                    display::virtual_display_supported()?;
                    let resolution = self
                        .virtual_resolution
                        .read(cx)
                        .selected_value()
                        .copied()
                        .unwrap_or(VirtualResolution::Adaptive);
                    let display_summary = match resolution {
                        VirtualResolution::Adaptive => t.virtual_display_match_viewer.to_string(),
                        VirtualResolution::Fixed(spec) => {
                            let format =
                                codec::virtual_format(spec.width, spec.height, spec.fps as u16)?;
                            i18n::fmt_virtual_display_size(
                                u32::from(format.width),
                                u32::from(format.height),
                            )
                        }
                    };
                    (
                        HostDisplayTarget::Virtual(resolution),
                        None,
                        display_summary,
                    )
                }
            };
            let (sender, events) = channel();
            let host_wake = self.wake.clone();
            let initial_iroh = crate::account::iroh_host_config_from_relay_info(
                &self.account.runtime.relay_info(),
            );
            let host = sharing::Host::start_with_iroh(
                SocketAddrV4::new(address, port),
                view_only,
                control_mode,
                privacy_screen,
                target,
                initial_iroh,
                move |event| {
                    let _ = sender.send(event);
                    host_wake.notify_one();
                },
            )?;
            let beacon = match random_instance_id() {
                Ok(instance_id) => {
                    let iface = local_interface_addresses()
                        .into_iter()
                        .find(|iface| iface.ip == address)
                        .unwrap_or(InterfaceAddress {
                            ip: address,
                            broadcast: None,
                        });
                    DiscoveryBeacon::start(HostAdvertisement {
                        instance_id,
                        port: host.address.port(),
                        host_name: local_hostname(),
                        platform: host_platform().to_string(),
                        display_label: display_summary.clone(),
                        view_only,
                        interfaces: vec![iface],
                    })
                    .ok()
                }
                Err(_) => None,
            };
            Ok(Sharing {
                host,
                events,
                peers: Vec::new(),
                controller: None,
                display_summary,
                active_format: None,
                _display: virtual_display,
                _beacon: beacon,
            })
        })();
        match result {
            Ok(sharing) => {
                self.sharing = Some(sharing);
                self.status = None;
                self.sync_account_sharing();
                self.sync_tray();
            }
            Err(err) => self.status = Some((format!("{err:#}"), true)),
        }
        cx.notify();
    }

    pub(crate) fn refresh_addresses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.local_ip.update(cx, |state, cx| {
            let prior = state.selected_value().cloned();
            let addresses = local_addresses();
            let row = prior
                .and_then(|prior| addresses.iter().position(|ip| *ip == prior))
                .unwrap_or(0);
            state.set_items(addresses, window, cx);
            state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
        });
    }

    pub(crate) fn refresh_displays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.display.update(cx, |state, cx| {
            let prior = state.selected_value().copied();
            let displays = display::display_choices();
            let row = prior
                .and_then(|prior| displays.iter().position(|choice| choice.source == prior))
                .unwrap_or(0);
            state.set_items(displays, window, cx);
            state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
        });
    }

    pub(crate) fn refresh_resolution_choices(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.virtual_resolution.update(cx, |state, cx| {
            let prior = state.selected_value().copied();
            let items = display::virtual_resolution_choices();
            let row = prior
                .and_then(|prior| items.iter().position(|choice| choice.value == prior))
                .unwrap_or(0);
            state.set_items(items, window, cx);
            state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
        });
        self.viewer_resolution.update(cx, |state, cx| {
            let prior = state.selected_value().copied();
            let items = display::viewer_resolution_choices();
            let row = prior
                .and_then(|prior| items.iter().position(|choice| choice.value == prior))
                .unwrap_or(0);
            state.set_items(items, window, cx);
            state.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
        });
    }

    #[cfg(target_os = "macos")]
    fn effective_video_viewport(
        &self,
        window: &Window,
    ) -> Option<platform::macos_video_layer::RectF> {
        let viewport = window.viewport_size();
        let captured = self.screen_bounds.get().map(|bounds| {
            platform::macos_video_layer::RectF::new(
                f64::from(f32::from(bounds.origin.x)),
                f64::from(f32::from(bounds.origin.y)),
                f64::from(f32::from(bounds.size.width)),
                f64::from(f32::from(bounds.size.height)),
            )
        });
        platform::macos_video_layer::resolve_video_viewport(
            captured,
            f64::from(f32::from(viewport.width)),
            f64::from(f32::from(viewport.height)),
            window.is_fullscreen(),
            f64::from(crate::ui::TITLEBAR_HEIGHT),
        )
    }

    #[cfg(target_os = "windows")]
    fn effective_video_viewport_px(&self, window: &Window) -> Option<(i32, i32, u32, u32)> {
        let viewport = window.viewport_size();
        let captured = self.screen_bounds.get().map(|bounds| {
            (
                f64::from(f32::from(bounds.origin.x)),
                f64::from(f32::from(bounds.origin.y)),
                f64::from(f32::from(bounds.size.width)),
                f64::from(f32::from(bounds.size.height)),
            )
        });
        resolve_windows_video_viewport_px(
            captured,
            f64::from(f32::from(viewport.width)),
            f64::from(f32::from(viewport.height)),
            window.is_fullscreen(),
            f64::from(crate::ui::TITLEBAR_HEIGHT),
            f64::from(window.scale_factor()),
        )
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn set_native_video_backdrop_transparent(
        &mut self,
        transparent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let theme = gpui_component::Theme::global_mut(cx);
        if transparent {
            let needs_update =
                !self.native_video_backdrop_transparent || theme.colors.background.a > 0.0;
            if needs_update {
                theme.colors.background = gpui::transparent_black();
                self.native_video_backdrop_transparent = true;
            }
            needs_update
        } else {
            let needs_update =
                self.native_video_backdrop_transparent || theme.colors.background.a < 1.0;
            if needs_update {
                let p = crate::ui::palette(window);
                theme.colors.background = gpui::rgb(p.canvas).into();
                self.native_video_backdrop_transparent = false;
            }
            needs_update
        }
    }

    #[cfg(target_os = "macos")]
    fn disable_native_video_layer_fallback(
        &mut self,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::debug::record_event("native_video_layer", reason);
        if let Some(mut layer) = self.native_video_layer.take() {
            layer.hide_and_flush();
        }
        self.set_native_video_backdrop_transparent(false, window, cx);
    }

    #[cfg(target_os = "windows")]
    fn disable_native_video_layer_fallback(
        &mut self,
        reason: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::debug::record_event("native_video_layer", reason);
        if let Some(mut layer) = self.native_video_layer.take() {
            let _ = layer.set_visible(false);
            let _ = layer.clear();
        }
        self.native_video_visible = false;
        self.native_video_presented_key = None;
        self.native_video_viewport_px = None;
        self.set_native_video_backdrop_transparent(false, window, cx);
    }

    #[cfg(target_os = "windows")]
    fn hide_and_clear_native_video_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.native_video_visible
            && self.native_video_presented_key.is_none()
            && self.native_video_viewport_px.is_none()
        {
            return;
        }
        let result = if let Some(layer) = self.native_video_layer.as_mut() {
            layer.set_visible(false).and_then(|()| layer.clear())
        } else {
            Ok(())
        };
        self.native_video_visible = false;
        self.native_video_presented_key = None;
        self.native_video_viewport_px = None;
        if let Err(err) = result {
            self.disable_native_video_layer_fallback(
                format!("hide/clear failed, falling back to gpui::surface: {err:#}"),
                window,
                cx,
            );
        }
    }

    #[cfg(target_os = "macos")]
    fn present_active_native_video_frame(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(viewport) = self.effective_video_viewport(window) else {
            return false;
        };
        let scale = f64::from(window.scale_factor());
        let active_frame = self.active_session().and_then(|tab| {
            tab.closed_notice
                .is_none()
                .then(|| {
                    tab.viewer.display_frame().map(|frame| {
                        (
                            tab.id,
                            tab.viewer.display_frame_seq(),
                            frame.width,
                            frame.height,
                            frame.surface.clone(),
                        )
                    })
                })
                .flatten()
        });
        let Some((tab_id, frame_seq, width, height, surface)) = active_frame else {
            return false;
        };
        let Some(layer) = self.native_video_layer.as_mut() else {
            return false;
        };
        if let Err(err) = layer.update_layout(viewport, width, height, scale) {
            self.disable_native_video_layer_fallback(
                format!("layout failed, falling back to gpui::surface: {err:#}"),
                window,
                cx,
            );
            return false;
        }
        let key = (tab_id, frame_seq);
        let switching_tab = layer
            .presented_key()
            .is_some_and(|(prev_tab, _)| prev_tab != tab_id);
        if switching_tab {
            layer.flush_image();
        }
        if layer.presented_key() != Some(key)
            && let Err(err) = layer.enqueue(&surface, key)
        {
            self.disable_native_video_layer_fallback(
                format!("enqueue failed, falling back to gpui::surface: {err:#}"),
                window,
                cx,
            );
            return false;
        }
        layer.set_visible(true);
        self.set_native_video_backdrop_transparent(true, window, cx);
        true
    }

    #[cfg(target_os = "windows")]
    fn present_active_native_video_frame(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(viewport_px) = self.effective_video_viewport_px(window) else {
            if let Some(layer) = self.native_video_layer.as_mut() {
                let _ = layer.set_bounds(0, 0, 0, 0);
            }
            self.native_video_visible = false;
            self.native_video_viewport_px = None;
            return false;
        };
        let active_idx = match self.active_tab {
            ActiveTab::Session(id) => self.sessions.iter().position(|tab| tab.id == id),
            ActiveTab::Home => None,
        };
        let Some(tab_idx) = active_idx else {
            return false;
        };
        let present_result: std::result::Result<bool, String> = {
            let tab = &self.sessions[tab_idx];
            if tab.closed_notice.is_some() {
                Ok(false)
            } else if let Some(frame) = tab.viewer.display_frame() {
                let tab_id = tab.id;
                let key = (tab_id, tab.viewer.display_frame_seq());
                if let Some(layer) = self.native_video_layer.as_mut() {
                    let switching_tab = self
                        .native_video_presented_key
                        .is_some_and(|(prev_tab, _)| prev_tab != tab_id);
                    let mut op: Result<()> = Ok(());
                    if switching_tab {
                        op = layer.clear();
                        self.native_video_presented_key = None;
                        self.native_video_viewport_px = None;
                        self.native_video_visible = false;
                    }
                    if op.is_ok() && !self.native_video_visible {
                        op = layer.set_visible(true);
                    }
                    let size_changed = self
                        .native_video_viewport_px
                        .is_none_or(|(_, _, w, h)| (w, h) != (viewport_px.2, viewport_px.3));
                    if op.is_ok() {
                        if self.native_video_presented_key != Some(key) || size_changed {
                            op = layer.present(frame, viewport_px);
                        } else if self.native_video_viewport_px != Some(viewport_px) {
                            op = layer.set_bounds(
                                viewport_px.0,
                                viewport_px.1,
                                viewport_px.2,
                                viewport_px.3,
                            );
                        }
                    }
                    match op {
                        Ok(()) => {
                            self.native_video_presented_key = Some(key);
                            self.native_video_viewport_px = Some(viewport_px);
                            self.native_video_visible = true;
                            Ok(true)
                        }
                        Err(err) => Err(format!(
                            "present failed, falling back to gpui::surface: {err:#}"
                        )),
                    }
                } else {
                    Ok(false)
                }
            } else {
                Ok(false)
            }
        };
        match present_result {
            Ok(true) => {
                self.set_native_video_backdrop_transparent(true, window, cx);
                true
            }
            Ok(false) => false,
            Err(reason) => {
                self.disable_native_video_layer_fallback(reason, window, cx);
                false
            }
        }
    }

    /// Keeps the native video layer visibility, geometry, and GPUI backdrop transparency
    /// synchronized with active tab, window resize, DPI change, fullscreen, and theme toggles.
    pub(crate) fn sync_native_video_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if self.is_native_video_visible() {
                let backdrop_was_opaque = !self.native_video_backdrop_transparent
                    || gpui_component::Theme::global(cx).colors.background.a > 0.0;
                if self.present_active_native_video_frame(window, cx) {
                    if backdrop_was_opaque {
                        window.refresh();
                    }
                } else {
                    window.refresh();
                }
            } else {
                #[cfg(target_os = "macos")]
                if let Some(layer) = self.native_video_layer.as_mut() {
                    layer.hide_and_flush();
                }
                #[cfg(target_os = "windows")]
                self.hide_and_clear_native_video_layer(window, cx);
                if self.set_native_video_backdrop_transparent(false, window, cx) {
                    window.refresh();
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (window, cx);
        }
    }

    fn can_bypass_gpui_render_on_vsync(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.is_native_video_visible()
                && self.native_video_backdrop_transparent
                && self
                    .native_video_layer
                    .as_ref()
                    .is_some_and(|layer| layer.is_visible())
        }
        #[cfg(target_os = "windows")]
        {
            self.is_native_video_visible()
                && self.native_video_backdrop_transparent
                && self.native_video_visible
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            false
        }
    }

    fn schedule_vsync_present(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vsync_frame_scheduled {
            return;
        }
        self.vsync_frame_scheduled = true;
        let entity = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |desktop, cx| {
                desktop.present_vsync_frame(window, cx);
            });
        });
        // On macOS (`CVDisplayLink`) and Windows (`VSyncProvider` / `DwmFlush`), GPUI drives
        // `on_next_frame` on compositor vsync without needing `window.refresh()`. Skipping
        // `window.refresh()` while the native video layer is active avoids marking the GPUI
        // scene dirty on steady-state 60-120 fps video frames.
        if !self.can_bypass_gpui_render_on_vsync() {
            window.refresh();
        }
    }

    fn present_vsync_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vsync_frame_scheduled = false;
        let mut changed = false;
        let mut focus_remote = false;
        let mut any_keep_armed = false;
        let mut coherence_refresh_tabs: Vec<u64> = Vec::new();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let native_layer_attached = self.native_video_layer.is_some();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let mut active_native_present = false;
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let mut active_native_needs_ui_notify = false;

        for tab in &mut self.sessions {
            if tab.closed_notice.is_some() {
                continue;
            }
            let is_active = self.active_tab == ActiveTab::Session(tab.id);
            let (frame, keep_armed) = tab.viewer.connection.take_frame_for_vsync();
            any_keep_armed |= keep_armed;
            if let Some(frame) = frame {
                let prev_dims = tab
                    .viewer
                    .frame
                    .as_ref()
                    .map(|prev| (prev.width, prev.height));
                let first_frame = prev_dims.is_none();
                let resolution_changed =
                    prev_dims.is_some_and(|dims| dims != (frame.width, frame.height));
                if first_frame {
                    tab.viewer.telemetry = tab.viewer.connection.telemetry();
                    if is_active
                        && tab.viewer.can_control
                        && !tab.viewer.paused_by_user
                        && (tab.viewer.auto_control_armed || tab.viewer.blur_suspended)
                        && window.is_window_active()
                    {
                        tab.viewer.controlling = true;
                        tab.viewer.auto_control_armed = false;
                        tab.viewer.blur_suspended = false;
                    }
                    if is_active && tab.viewer.controlling {
                        focus_remote = true;
                    }
                }
                let frame_w = frame.width;
                let frame_h = frame.height;
                tab.viewer.frame = Some(frame);
                tab.viewer.frame_seq = tab.viewer.frame_seq.wrapping_add(1).max(1);
                if let Some(coherence) = tab.viewer.coherence.as_ref()
                    && let Some(latest_frame) = tab.viewer.frame.as_ref()
                {
                    coherence.update_frame(latest_frame, tab.viewer.frame_seq);
                    if !coherence.projected_windows.is_empty() {
                        coherence_refresh_tabs.push(tab.id);
                    }
                }
                let encoded_bytes = tab.viewer.connection.last_presented_encoded_bytes();
                let overlay_cleared = tab
                    .viewer
                    .static_overlay
                    .on_video_frame(
                        tab.viewer.frame_seq,
                        frame_w,
                        frame_h,
                        encoded_bytes,
                        Instant::now(),
                    )
                    .map(|old_overlay| {
                        let _ = window.drop_image(old_overlay);
                    })
                    .is_some();
                if tab.viewer.rewind.is_some() {
                    // Live stream stays alive and keeps filling the ring buffer, while display
                    // remains pinned to the rewound frame until the user returns to Live.
                    continue;
                }
                if is_active {
                    #[cfg(any(target_os = "macos", target_os = "windows"))]
                    if native_layer_attached && tab.viewer.coherence.is_none() {
                        active_native_present = true;
                        if first_frame
                            || resolution_changed
                            || overlay_cleared
                            || !self.native_video_backdrop_transparent
                        {
                            active_native_needs_ui_notify = true;
                        }
                    } else {
                        changed = true;
                    }
                    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                    {
                        let _ = (resolution_changed, overlay_cleared);
                        changed = true;
                    }
                } else if first_frame {
                    changed = true;
                }
            }
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if active_native_present {
            let presented = self.present_active_native_video_frame(window, cx);
            if !presented || active_native_needs_ui_notify {
                changed = true;
            }
        }

        if focus_remote {
            window.focus(&self.remote_focus);
        }
        for tab_id in coherence_refresh_tabs {
            self.refresh_coherence_windows_for_tab(tab_id, cx);
        }
        if changed {
            cx.notify();
        }
        if any_keep_armed {
            self.schedule_vsync_present(window, cx);
        }
    }

    pub(crate) fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut schedule_vsync = false;
        enum IncomingClipboard {
            Data(remoters_core::session::ClipboardData),
            Files(Vec<std::path::PathBuf>),
        }
        let mut viewer_clipboard: Option<IncomingClipboard> = None;
        let mut viewer_became_ready = false;
        let mut clear_code_input = false;
        let mut focus_remote = false;
        let mut mute_dirty = false;
        let mut active_closed = false;

        let mut tray_commands = Vec::new();
        if let Some(tray) = self.tray.as_ref() {
            while let Some(cmd) = tray.try_recv() {
                tray_commands.push(cmd);
            }
        }
        for cmd in tray_commands {
            match cmd {
                crate::tray::TrayCommand::ShowWindow => {
                    crate::tray::show_main_window(window, cx);
                    changed = true;
                }
                crate::tray::TrayCommand::ToggleSharing => {
                    if self.is_sharing_active() {
                        self.stop_sharing(cx);
                    } else {
                        self.role = Role::Share;
                        self.active_tab = ActiveTab::Home;
                        self.share(cx);
                        if !self.is_sharing_active() && !self.is_ipc_managed() {
                            crate::tray::show_main_window(window, cx);
                        }
                    }
                    changed = true;
                }
                crate::tray::TrayCommand::CopyInvite => {
                    if let Some(ipc) = &self.service_ipc
                        && ipc.snapshot.sharing
                    {
                        let addr = resolve_service_display_endpoint(&ipc.snapshot);
                        let code = ipc.snapshot.pairing_code.as_deref().unwrap_or("");
                        if !addr.is_empty() || !code.is_empty() {
                            let text = format!("{addr}  {code}");
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            self.status = Some((i18n::tr().address_copied.into(), false));
                            changed = true;
                        }
                    } else if let Some(sharing) = &self.sharing {
                        let text = format!("{}  {}", sharing.host.address, sharing.host.code);
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        self.status = Some((i18n::tr().address_copied.into(), false));
                        changed = true;
                    }
                }
                crate::tray::TrayCommand::Quit => {
                    self.allow_quit
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.local_approvals
                        .clear_all("Host desktop app is shutting down.");
                    self.release_active_input();
                    self.local_webrtc_offer_slot.set(None);
                    self.sharing = None;
                    let tab_ids: Vec<u64> = self.sessions.iter().map(|t| t.id).collect();
                    for tid in tab_ids {
                        self.close_coherence_windows_for_tab(tid, cx);
                    }
                    self.sessions.clear();
                    self.tray = None;
                    cx.quit();
                    return;
                }
            }
        }

        let mut reconnect_wakes: Vec<Duration> = Vec::new();
        let mut privacy_sync_targets: Vec<(u64, String)> = Vec::new();
        let mut coherence_sync_tabs: Vec<u64> = Vec::new();
        let mut coherence_close_tabs: Vec<u64> = Vec::new();
        let mut active_rewind_frame_updated = false;
        for tab in &mut self.sessions {
            let is_active = self.active_tab == ActiveTab::Session(tab.id);
            if let Some(rewind) = tab.viewer.rewind.as_mut()
                && rewind.poll_output()
                && is_active
            {
                active_rewind_frame_updated = true;
                changed = true;
            }
            if let Some(job) = tab.viewer.replay_save_job.as_ref()
                && let Ok(outcome) = job.rx.try_recv()
            {
                tab.viewer.replay_save_job = None;
                if tab
                    .viewer
                    .transfer_notice
                    .as_ref()
                    .is_some_and(|(_, _, active, _)| *active)
                {
                    tab.viewer.transfer_notice = None;
                }
                match outcome {
                    Ok(saved) => {
                        tab.viewer.replay_saved_toast = Some(crate::replay_dvr::SavedClipToast {
                            path: saved.path,
                            duration_secs: saved.duration_secs,
                            size_bytes: saved.size_bytes,
                            created_at: Instant::now(),
                            persist_for_fixture: false,
                        });
                    }
                    Err(err) => {
                        tab.viewer.transfer_notice = Some((
                            i18n::fmt_replay_save_failed(&err),
                            true,
                            false,
                            Instant::now(),
                        ));
                    }
                }
                if is_active {
                    changed = true;
                }
            }
            if let Some(toast) = tab.viewer.replay_saved_toast.as_ref()
                && !toast.persist_for_fixture
                && toast.created_at.elapsed() >= Duration::from_secs(7)
            {
                tab.viewer.replay_saved_toast = None;
                if is_active {
                    changed = true;
                }
            }
            if let Some(rx) = tab.viewer.remote_privacy_rx.as_ref()
                && let Ok(res) = rx.try_recv()
            {
                let was_busy = tab.viewer.remote_privacy_busy;
                tab.viewer.remote_privacy_busy = false;
                tab.viewer.remote_privacy_rx = None;
                match res {
                    Ok(enabled) => {
                        tab.viewer.remote_privacy_screen = enabled;
                        if was_busy {
                            tab.viewer.transfer_notice = Some((
                                if enabled {
                                    i18n::tr().privacy_screen_enabled_notice.into()
                                } else {
                                    i18n::tr().privacy_screen_disabled_notice.into()
                                },
                                false,
                                false,
                                Instant::now(),
                            ));
                        }
                    }
                    Err(err) => {
                        if was_busy {
                            tab.viewer.transfer_notice = Some((err, true, false, Instant::now()));
                        }
                    }
                }
                if is_active {
                    changed = true;
                }
            }
            let mut closed = None;
            for event in tab.viewer.connection.events.try_iter() {
                match event {
                    viewer::Event::Ready(can_control) => {
                        tab.viewer.was_established = true;
                        tab.viewer.can_control = can_control;
                        if tab.reconnecting.take().is_some() {
                            mute_dirty = true;
                        }
                        if tab.viewer.host_cursor_mode {
                            tab.viewer.connection.set_host_cursor_embedded(true);
                        }
                        if can_control
                            && let Some(sidecar) = tab.viewer.sidecar.as_mut()
                            && !sidecar.request_sent
                        {
                            tab.viewer.connection.send_kvm(
                                remoters_core::KvmControlMessage::SidecarRequest(sidecar.spec),
                            );
                            sidecar.request_sent = true;
                        }
                        if can_control
                            && let Some(device_id) = tab.reconnect.remote_control_device_id.clone()
                        {
                            privacy_sync_targets.push((tab.id, device_id));
                        }
                        if is_active
                            && can_control
                            && !tab.viewer.paused_by_user
                            && (tab.viewer.auto_control_armed || tab.viewer.blur_suspended)
                            && window.is_window_active()
                        {
                            tab.viewer.controlling = true;
                            tab.viewer.auto_control_armed = false;
                            tab.viewer.blur_suspended = false;
                            focus_remote = true;
                        }
                        if is_active {
                            self.last_clipboard_hash = None;
                            viewer_became_ready = can_control;
                        }
                        clear_code_input = true;
                        changed = true;
                    }
                    viewer::Event::Cursor(update) => {
                        let bounds = is_active.then(|| self.screen_bounds.get()).flatten();
                        let dpi = window.scale_factor();
                        let next_image = update.custom.as_ref().and_then(|custom| {
                            let draw_scale =
                                cursor_draw_scale(bounds, tab.viewer.frame.as_ref(), custom);
                            register_custom_cursor_render(custom, draw_scale, dpi, cx)
                        });
                        let had_image = tab.viewer.remote_cursor_image.is_some();
                        if let Some(old_cursor) = tab.viewer.remote_cursor_image.take() {
                            release_custom_cursor(old_cursor, window, cx);
                        }
                        let shape_changed = tab.viewer.remote_cursor != update.shape;
                        tab.viewer.remote_cursor = update.shape;
                        tab.viewer.remote_cursor_image = next_image;
                        if is_active
                            && (shape_changed
                                || had_image
                                || tab.viewer.remote_cursor_image.is_some())
                        {
                            changed = true;
                        }
                    }
                    viewer::Event::StaticFrame(batch) => {
                        let dims_match = tab.viewer.frame.as_ref().is_none_or(|f| {
                            f.width == u32::from(batch.frame_width)
                                && f.height == u32::from(batch.frame_height)
                        });
                        if tab.viewer.static_full_color_enabled
                            && dims_match
                            && let Ok((applied, old_overlay)) = tab
                                .viewer
                                .static_overlay
                                .apply_batch(&batch, tab.viewer.frame_seq)
                        {
                            if let Some(old_overlay) = old_overlay {
                                let _ = window.drop_image(old_overlay);
                            }
                            if applied && is_active {
                                changed = true;
                            }
                        }
                    }
                    viewer::Event::Clipboard(data) => {
                        if is_active {
                            viewer_clipboard = Some(IncomingClipboard::Data(data));
                            changed = true;
                        }
                    }
                    viewer::Event::ClipboardFiles(paths) => {
                        if is_active {
                            viewer_clipboard = Some(IncomingClipboard::Files(paths));
                            changed = true;
                        }
                    }
                    viewer::Event::HostDisplays {
                        displays,
                        active_id,
                    } => {
                        if super::state::apply_host_displays(
                            &mut tab.viewer.host_displays,
                            &mut tab.viewer.active_display_id,
                            displays,
                            active_id,
                        ) && is_active
                        {
                            changed = true;
                        }
                    }
                    viewer::Event::Kvm(message) => {
                        if let remoters_core::KvmControlMessage::SidecarAck {
                            ok,
                            display_id,
                            message: reason,
                        } = message
                        {
                            let mut enter_borderless_fullscreen = false;
                            if let Some(sidecar) = tab.viewer.sidecar.as_mut() {
                                sidecar.apply_ack(ok, display_id.clone(), reason.clone());
                                if ok {
                                    tab.viewer.control_bar_hidden = true;
                                    tab.viewer.session_menu_open = false;
                                    enter_borderless_fullscreen =
                                        is_active && sidecar.borderless_fullscreen;
                                }
                            }
                            if ok {
                                if is_active && tab.viewer.can_control && window.is_window_active()
                                {
                                    tab.viewer.controlling = true;
                                    focus_remote = true;
                                }
                                if enter_borderless_fullscreen && !window.is_fullscreen() {
                                    window.toggle_fullscreen();
                                }
                            } else {
                                let err_text = reason.unwrap_or_else(|| {
                                    "Host rejected wireless display request.".to_owned()
                                });
                                tab.viewer.transfer_notice =
                                    Some((err_text, true, false, Instant::now()));
                            }
                            if is_active {
                                changed = true;
                            }
                        }
                    }
                    viewer::Event::MicStatus { enabled, error } => {
                        tab.viewer.mic_enabled = enabled;
                        if let Some(err) = error {
                            let s = i18n::tr();
                            let message = match err {
                                viewer::MicStatusError::ViewOnly => s.mic_view_only_disabled.into(),
                                viewer::MicStatusError::PermissionDenied => {
                                    s.mic_permission_denied.into()
                                }
                                viewer::MicStatusError::NoDevice => s.mic_no_device.into(),
                                viewer::MicStatusError::Rejected => s.mic_rejected.into(),
                                viewer::MicStatusError::Unavailable(detail) => {
                                    if detail.trim().is_empty() {
                                        s.mic_unavailable.into()
                                    } else {
                                        format!("{} ({})", s.mic_unavailable, detail.trim())
                                    }
                                }
                            };
                            tab.viewer.transfer_notice =
                                Some((message, true, false, Instant::now()));
                        }
                        if is_active {
                            changed = true;
                        }
                    }
                    viewer::Event::Coherence(coherence_event) => {
                        use remoters_core::CoherenceHostEvent;
                        match coherence_event {
                            CoherenceHostEvent::ModeChanged { enabled: true } => {
                                if tab.viewer.coherence.is_none() {
                                    let state = crate::coherence::CoherenceClientState::new(
                                        tab.title.clone(),
                                        tab.viewer.can_control,
                                        crate::coherence::RemoteHostOs::Unknown,
                                    );
                                    if let Some(frame) = tab.viewer.frame.as_ref() {
                                        state.update_frame(frame, tab.viewer.frame_seq);
                                    }
                                    tab.viewer.coherence = Some(state);
                                }
                                if is_active {
                                    changed = true;
                                }
                            }
                            CoherenceHostEvent::ModeChanged { enabled: false } => {
                                if tab.viewer.coherence.is_some() {
                                    coherence_close_tabs.push(tab.id);
                                    if is_active {
                                        changed = true;
                                    }
                                }
                            }
                            CoherenceHostEvent::Snapshot {
                                generation,
                                screen_width,
                                screen_height,
                                atlas_width,
                                atlas_height,
                                windows,
                            } => {
                                if let Some(coherence) = tab.viewer.coherence.as_mut()
                                    && coherence.apply_snapshot(
                                        generation,
                                        screen_width,
                                        screen_height,
                                        atlas_width,
                                        atlas_height,
                                        windows,
                                    )
                                {
                                    coherence_sync_tabs.push(tab.id);
                                    if is_active {
                                        changed = true;
                                    }
                                }
                            }
                            CoherenceHostEvent::AppsList { apps } => {
                                if let Some(coherence) = tab.viewer.coherence.as_mut() {
                                    coherence.apply_apps_list(apps);
                                    if is_active {
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    viewer::Event::Transfer {
                        message,
                        error,
                        active,
                    } => {
                        tab.viewer.transfer_notice = Some((message, error, active, Instant::now()));
                        if is_active {
                            changed = true;
                        }
                    }
                    viewer::Event::TransferProgress(progress) => {
                        tab.viewer.transfer_progress = Some(progress);
                        if is_active {
                            changed = true;
                        }
                    }
                    viewer::Event::TransferFinished {
                        transfer_id,
                        message,
                        error,
                        ..
                    } => {
                        tab.viewer.connection.clear_transfer_cancel(transfer_id);
                        if tab
                            .viewer
                            .transfer_progress
                            .as_ref()
                            .is_some_and(|p| p.transfer_id == transfer_id)
                        {
                            tab.viewer.transfer_progress = None;
                        }
                        if let Some(message) = message {
                            tab.viewer.transfer_notice =
                                Some((message, error, false, Instant::now()));
                        }
                        if is_active {
                            changed = true;
                        }
                    }
                    viewer::Event::Closed(result) => {
                        closed = Some(result);
                        changed = true;
                    }
                }
            }
            if let Some(result) = closed {
                tab.viewer.controlling = false;
                tab.viewer.mic_enabled = false;
                tab.viewer.session_menu_open = false;
                tab.viewer.menu_drag = None;
                tab.viewer.transfer_progress = None;
                tab.viewer.large_clipboard_prompt = None;
                if let Some(old_overlay) = tab.viewer.static_overlay.clear_active() {
                    let _ = window.drop_image(old_overlay);
                }
                if tab.viewer.coherence.is_some() {
                    coherence_close_tabs.push(tab.id);
                }
                tab.viewer.rewind = None;
                tab.viewer
                    .connection
                    .replay_dvr()
                    .set_preset(remoters_core::replay::ReplayDurationPreset::Off);
                let err_msg = match &result {
                    Ok(()) => None,
                    Err(err) => Some(format!("{err:#}")),
                };
                let already_reconnecting = tab.reconnecting.is_some();
                let current_attempt = tab.reconnecting.as_ref().map_or(0, |r| r.attempt);
                if should_auto_reconnect_on_close(
                    tab.viewer.was_established,
                    already_reconnecting,
                    err_msg.as_deref(),
                ) && current_attempt < AUTO_RECONNECT_MAX_ATTEMPTS
                {
                    let next_attempt = current_attempt + 1;
                    let delay = auto_reconnect_delay_for_attempt(next_attempt);
                    tab.viewer.frame = None;
                    tab.reconnecting = Some(SessionReconnectState {
                        attempt: next_attempt,
                        max_attempts: AUTO_RECONNECT_MAX_ATTEMPTS,
                        next_retry_at: Some(Instant::now() + delay),
                        last_error: err_msg.unwrap_or_default(),
                        dialing: false,
                    });
                    reconnect_wakes.push(delay);
                } else {
                    tab.reconnecting = None;
                    tab.closed_notice = Some(match result {
                        Ok(()) => (i18n::tr().session_disconnected.into(), false),
                        Err(err) => (format!("{err:#}"), true),
                    });
                }
                mute_dirty = true;
                if is_active {
                    active_closed = true;
                }
            } else if tab.closed_notice.is_none()
                && tab.reconnecting.is_none()
                && tab.viewer.connection.has_pending_frames()
            {
                schedule_vsync = true;
            }

            if is_active
                && tab.closed_notice.is_none()
                && tab.reconnecting.is_none()
                && let Some(CustomCursorRender::Native {
                    id: _,
                    ref source,
                    registered_scale,
                    registered_dpi,
                }) = tab.viewer.remote_cursor_image
            {
                let draw_scale =
                    cursor_draw_scale(self.screen_bounds.get(), tab.viewer.frame.as_ref(), source);
                let dpi = window.scale_factor();
                if (draw_scale - registered_scale).abs() > 0.08
                    || (dpi - registered_dpi).abs() > 0.05
                {
                    let source = source.clone();
                    if let Some(updated) =
                        register_custom_cursor_render(&source, draw_scale, dpi, cx)
                    {
                        if let Some(old_cursor) = tab.viewer.remote_cursor_image.take() {
                            release_custom_cursor(old_cursor, window, cx);
                        }
                        tab.viewer.remote_cursor_image = Some(updated);
                        changed = true;
                    }
                }
            }
        }
        for delay in reconnect_wakes {
            self.schedule_reconnect_wake(delay, cx);
        }
        for tab_id in coherence_close_tabs {
            self.close_coherence_windows_for_tab(tab_id, cx);
            if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id) {
                tab.viewer.coherence = None;
            }
        }
        for tab_id in coherence_sync_tabs {
            self.sync_coherence_windows(tab_id, cx);
        }
        for (tab_id, device_id) in privacy_sync_targets {
            if let Some(rx) = self.fetch_remote_privacy_screen(device_id)
                && let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            {
                tab.viewer.remote_privacy_rx = Some(rx);
            }
        }
        if self.process_due_reconnects(window, cx) {
            changed = true;
        }

        if active_closed {
            self.pressed_buttons.clear();
            self.modifiers = [false; 4];
            self.platform_chord_keys.clear();
            self.last_sent_move = None;
            self.last_clipboard_hash = None;
            self.screen_bounds.set(None);
            self.sync_native_video_layer(window, cx);
        } else if active_rewind_frame_updated {
            self.sync_native_video_layer(window, cx);
        }
        if mute_dirty {
            self.sync_session_audio_mute();
        }
        if clear_code_input {
            self.code
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if focus_remote {
            window.focus(&self.remote_focus);
        }
        if let Some(incoming) = viewer_clipboard {
            match incoming {
                IncomingClipboard::Data(data) => {
                    self.last_clipboard_hash = Some(clipboard::write_clipboard(cx, data));
                }
                IncomingClipboard::Files(paths) => {
                    if let Some(hash) = clipboard::write_clipboard_files(&paths) {
                        self.last_clipboard_hash = Some(hash);
                    }
                }
            }
            changed = true;
        }

        let mut host_clipboard: Option<IncomingClipboard> = None;
        let mut seed_host_clipboard = false;
        let mut sync_host_iroh = false;
        if let Some(sharing) = self.sharing.as_mut() {
            let mut stopped = false;
            for event in sharing.events.try_iter() {
                changed = true;
                match event {
                    HostEvent::PeersChanged {
                        peers,
                        controller,
                        active_format,
                    } => {
                        let first_peer = sharing.peers.is_empty() && !peers.is_empty();
                        sharing.peers = peers;
                        sharing.controller = controller;
                        sharing.active_format = active_format;
                        if first_peer {
                            seed_host_clipboard = true;
                        }
                        if sharing.peers.is_empty() {
                            self.last_clipboard_hash = None;
                        } else {
                            self.status = None;
                        }
                    }
                    HostEvent::IrohReady(_) => {
                        sync_host_iroh = true;
                    }
                    HostEvent::Clipboard(data) => {
                        host_clipboard = Some(IncomingClipboard::Data(data));
                    }
                    HostEvent::ClipboardFiles(paths) => {
                        let count = paths.len();
                        host_clipboard = Some(IncomingClipboard::Files(paths));
                        self.status = Some((i18n::fmt_synced_clipboard_files(count), false));
                    }
                    HostEvent::FileReceived(file) => {
                        self.status = Some((i18n::fmt_saved_file(&file.relative_path), false));
                    }
                    HostEvent::FileDropDelivered(outcome) => {
                        let message = match &outcome {
                            crate::platform::file_drop::DropDeliveryOutcome::DeliveredToDesktop {
                                count,
                                ..
                            } => i18n::fmt_delivered_files_to_desktop(*count),
                            crate::platform::file_drop::DropDeliveryOutcome::DeliveredToFolder {
                                count,
                                directory,
                            } => {
                                let name = directory
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| directory.display().to_string());
                                i18n::fmt_delivered_files_to_folder(*count, &name)
                            }
                            crate::platform::file_drop::DropDeliveryOutcome::DeliveredToWindow {
                                count,
                            } => i18n::fmt_delivered_files_to_window(*count),
                            crate::platform::file_drop::DropDeliveryOutcome::SavedToDownloads {
                                count,
                                ..
                            } => i18n::fmt_saved_files_to_downloads(*count),
                        };
                        self.status = Some((message, false));
                    }
                    HostEvent::Finished(result) => match result {
                        Ok(()) => {
                            if self.status.as_ref().is_some_and(|(_, is_err)| *is_err) {
                                self.status = None;
                            }
                        }
                        Err(err) => {
                            let msg = format!("{err:#}");
                            if !crate::headless::is_transient_peer_disconnect(&msg) {
                                self.status = Some((i18n::fmt_session_ended(&msg), true));
                            }
                        }
                    },
                    HostEvent::Stopped => stopped = true,
                }
            }
            if stopped {
                self.sharing = None;
                self.reveal = false;
                self.last_clipboard_hash = None;
                self.sync_account_sharing();
                sync_host_iroh = false;
            }
        }
        if sync_host_iroh {
            self.sync_account_sharing();
        }
        if let Some(incoming) = host_clipboard {
            match incoming {
                IncomingClipboard::Data(data) => {
                    self.last_clipboard_hash = Some(clipboard::write_clipboard(cx, data));
                }
                IncomingClipboard::Files(paths) => {
                    if let Some(hash) = clipboard::write_clipboard_files(&paths) {
                        self.last_clipboard_hash = Some(hash);
                    }
                }
            }
            changed = true;
        } else if seed_host_clipboard {
            self.last_clipboard_hash = clipboard::read_local_clipboard_hash(cx);
        }

        // Decouple chrome/account/discovery/clipboard housekeeping from 60-120 fps video
        // frame wakeups while guaranteeing deferred events are drained within ~350 ms.
        let has_live_session = self
            .sessions
            .iter()
            .any(|tab| tab.closed_notice.is_none() && tab.reconnecting.is_none());
        let decision = HOUSEKEEPING_GATE
            .with(|gate| gate.borrow_mut().decide(Instant::now(), has_live_session));
        match decision {
            HousekeepingDecision::RunNow => {
                if self.active_session().is_some_and(|tab| {
                    tab.closed_notice.is_none()
                        && tab.reconnecting.is_none()
                        && tab.viewer.can_control
                }) && self.last_clipboard_hash.is_none()
                    && self.sync_clipboard(cx)
                {
                    changed = true;
                }
                if self.active_tab == ActiveTab::Home && self.sync_discovered() {
                    changed = true;
                }
                let (account_changed, account_notice) = self.account.poll(window, cx);
                if account_changed {
                    changed = true;
                    let signed_in_now = self.account.user.is_some();
                    if signed_in_now != self.last_account_signed_in {
                        self.last_account_signed_in = signed_in_now;
                        if self.is_ipc_managed() {
                            self.sync_service_account(cx);
                        }
                    }
                    if let Some(sharing) = self.sharing.as_ref()
                        && let Some(cfg) = crate::account::iroh_host_config_from_relay_info(
                            &self.account.runtime.relay_info(),
                        )
                    {
                        sharing.host.configure_iroh(cfg);
                    }
                    if let Some(device) = self.account.selected_device().cloned() {
                        self.ensure_device_preview(
                            &device.device_id,
                            device.host_address.as_deref(),
                            device.pairing_code.as_deref(),
                            false,
                        );
                    }
                }
                let mut replaced_previews = Vec::new();
                if self.previews.poll(&mut replaced_previews) {
                    for old in replaced_previews {
                        let _ = window.drop_image(old);
                    }
                    changed = true;
                }
                if let Some(notice) = account_notice {
                    self.status = Some(notice);
                    changed = true;
                }
                if self.update.poll() {
                    changed = true;
                }
            }
            HousekeepingDecision::Defer { schedule_after } => {
                if viewer_became_ready && self.last_clipboard_hash.is_none() {
                    self.sync_clipboard(cx);
                }
                if let Some(delay) = schedule_after {
                    let wake = self.wake.clone();
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(delay).await;
                        HOUSEKEEPING_GATE.with(|gate| gate.borrow_mut().mark_timer_fired());
                        wake.notify_one();
                    })
                    .detach();
                }
            }
        }
        if schedule_vsync {
            self.schedule_vsync_present(window, cx);
        }
        if let Some(update) = self
            .service_poll_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.service_poll_in_flight = false;
            self.service_poll_rx = None;
            let mut sync_account = false;
            if self.service_status != update.platform_status {
                self.service_status = update.platform_status;
                changed = true;
                sync_account = true;
            }
            match update.connected {
                Some((client, snapshot)) => {
                    if self.sharing.is_some() {
                        self.sharing = None;
                        self.reveal = false;
                        self.last_clipboard_hash = None;
                        changed = true;
                        sync_account = true;
                    }
                    let snapshot_changed = self
                        .service_ipc
                        .as_ref()
                        .is_none_or(|prev| prev.snapshot != snapshot);
                    let newly_connected = self.service_ipc.is_none();
                    self.service_ipc = Some(ServiceIpcState { client, snapshot });
                    if snapshot_changed {
                        self.apply_service_snapshot_to_form(window, cx);
                        changed = true;
                    }
                    if newly_connected {
                        sync_account = true;
                    }
                    if let Some(ipc) = self.service_ipc.as_ref() {
                        let gui_storage = self.account.runtime.storage_snapshot();
                        if service_needs_account_sync(&ipc.snapshot, &gui_storage) {
                            let fp = account_sync_fingerprint(&gui_storage);
                            let in_cooldown = self.last_service_account_sync.as_ref().is_some_and(
                                |(prev_fp, prev_at)| {
                                    prev_fp == &fp && prev_at.elapsed() < SERVICE_ACCOUNT_SYNC_COOLDOWN
                                },
                            );
                            if !in_cooldown {
                                self.sync_service_account(cx);
                            }
                        }
                    }
                }
                None => {
                    if self.service_ipc.is_some() {
                        self.service_ipc = None;
                        self.service_synced_config = None;
                        changed = true;
                        sync_account = true;
                    }
                }
            }
            if sync_account {
                self.sync_account_sharing();
            }
        }
        if !self.service_cmd_rxs.is_empty() {
            let mut completed = Vec::new();
            let mut still_pending = Vec::with_capacity(self.service_cmd_rxs.len());
            for rx in self.service_cmd_rxs.drain(..) {
                match rx.try_recv() {
                    Ok(outcome) => completed.push(outcome),
                    Err(std::sync::mpsc::TryRecvError::Empty) => still_pending.push(rx),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                }
            }
            self.service_cmd_rxs = still_pending;
            self.service_cmd_busy = !self.service_cmd_rxs.is_empty();
            for outcome in completed {
                if let Some(snapshot) = outcome.snapshot {
                    if let Some(ipc) = self.service_ipc.as_mut() {
                        ipc.snapshot = snapshot;
                    }
                    self.apply_service_snapshot_to_form(window, cx);
                }
                if let Some(notice) = outcome.notice {
                    self.status = Some(notice);
                }
                if outcome.refresh_after {
                    self.trigger_service_poll();
                }
                changed = true;
            }
        }
        if let Some(result) = self
            .service_action_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.service_busy = false;
            self.service_action_rx = None;
            self.service_status = result.status;
            let s = i18n::tr();
            match result.outcome {
                Ok(()) => {
                    if result.install && self.sharing.is_some() {
                        self.sharing = None;
                        self.reveal = false;
                        self.last_clipboard_hash = None;
                    }
                    self.sync_account_sharing();
                    self.trigger_service_poll();
                    let message = if result.install {
                        s.service_install_ok
                    } else {
                        s.service_uninstall_ok
                    };
                    self.status = Some((message.into(), false));
                }
                Err(_) if result.cancelled => {}
                Err(err) => {
                    self.status = Some((err, true));
                }
            }
            changed = true;
        }
        if self.sync_pending_approval_attention(window, cx) {
            changed = true;
        }
        self.sync_tray();
        if changed {
            cx.notify();
        }
    }
}

pub(super) fn query_platform_service_status() -> ServicePlatformStatus {
    #[cfg(target_os = "macos")]
    {
        crate::macos_service::query_service_status()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows_service::query_service_status()
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_service::query_service_status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        ServicePlatformStatus::NotInstalled
    }
}

pub(super) fn probe_ipc_service(
    preferred: Option<&IpcEndpoint>,
) -> Option<(HostServiceClient, HostServiceSnapshot)> {
    if let Some(endpoint) = preferred {
        let client = HostServiceClient::new(endpoint.clone());
        return client.try_get_snapshot().map(|snapshot| (client, snapshot));
    }
    HostServiceClient::connect_available()
}

fn default_service_config_dir() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some(crate::macos_service::SERVICE_SUPPORT_DIR.to_owned())
    }
    #[cfg(target_os = "windows")]
    {
        Some(crate::windows_service::SERVICE_SUPPORT_DIR.to_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

fn install_platform_service(config: &ServiceConfig) -> ServiceActionResult {
    #[cfg(target_os = "macos")]
    {
        crate::macos_service::install_service_with_admin_prompt(config)
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows_service::install_service_with_uac_prompt(config)
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_service::install_service_with_prompt(config)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = config;
        ServiceActionResult {
            install: true,
            status: ServicePlatformStatus::NotInstalled,
            outcome: Err("Background system service is not supported on this platform.".to_owned()),
            cancelled: false,
        }
    }
}

fn uninstall_platform_service() -> ServiceActionResult {
    #[cfg(target_os = "macos")]
    {
        crate::macos_service::uninstall_service_with_admin_prompt()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows_service::uninstall_service_with_uac_prompt()
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_service::uninstall_service_with_prompt()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        ServiceActionResult {
            install: false,
            status: ServicePlatformStatus::NotInstalled,
            outcome: Err("Background system service is not supported on this platform.".to_owned()),
            cancelled: false,
        }
    }
}

fn cursor_draw_scale(
    bounds: Option<gpui::Bounds<gpui::Pixels>>,
    frame: Option<&platform::VideoFrame>,
    custom: &CursorImage,
) -> f32 {
    if let (Some(bounds), Some(frame)) = (bounds, frame)
        && frame.width > 0
        && frame.height > 0
    {
        let scale = (f32::from(bounds.size.width) / frame.width as f32)
            .min(f32::from(bounds.size.height) / frame.height as f32);
        if scale.is_finite() && scale > 0.0 {
            return scale.clamp(0.5, 2.0);
        }
    }
    if custom.width > 48 || custom.height > 48 {
        0.5
    } else {
        1.0
    }
}

fn register_custom_cursor_render(
    custom: &CursorImage,
    draw_scale: f32,
    window_scale_factor: f32,
    cx: &App,
) -> Option<CustomCursorRender> {
    let display_width = (f32::from(custom.width) * draw_scale).clamp(1.0, 128.0);
    let display_height = (f32::from(custom.height) * draw_scale).clamp(1.0, 128.0);
    #[cfg(target_os = "windows")]
    let (width, height, hotspot_x, hotspot_y, rgba) = {
        let phys_w = ((display_width * window_scale_factor).round() as u16).clamp(1, 128);
        let phys_h = ((display_height * window_scale_factor).round() as u16).clamp(1, 128);
        let (w, h, hx, hy, scaled) = codec::scale_cursor_rgba(
            custom.width,
            custom.height,
            custom.hotspot_x,
            custom.hotspot_y,
            &custom.rgba,
            phys_w,
            phys_h,
        );
        (
            u32::from(w),
            u32::from(h),
            f32::from(hx),
            f32::from(hy),
            scaled,
        )
    };
    #[cfg(not(target_os = "windows"))]
    let (width, height, hotspot_x, hotspot_y, rgba) = (
        u32::from(custom.width),
        u32::from(custom.height),
        f32::from(custom.hotspot_x),
        f32::from(custom.hotspot_y),
        custom.rgba.clone(),
    );

    if let Some(id) = cx.register_custom_cursor(gpui::CustomCursorImage {
        width,
        height,
        hotspot_x,
        hotspot_y,
        display_width,
        display_height,
        rgba,
    }) {
        return Some(CustomCursorRender::Native {
            id,
            source: custom.clone(),
            registered_scale: draw_scale,
            registered_dpi: window_scale_factor,
        });
    }

    let bgra = codec::rgba_bytes_to_bgra(&custom.rgba);
    let buffer =
        image::RgbaImage::from_raw(u32::from(custom.width), u32::from(custom.height), bgra)?;
    let frame = image::Frame::new(buffer);
    Some(CustomCursorRender::Fallback {
        image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame])),
        width: custom.width,
        height: custom.height,
        hotspot_x: custom.hotspot_x,
        hotspot_y: custom.hotspot_y,
    })
}

fn release_custom_cursor(cursor: CustomCursorRender, window: &mut Window, cx: &mut App) {
    match cursor {
        CustomCursorRender::Native { id, .. } => cx.unregister_custom_cursor(id),
        CustomCursorRender::Fallback { image, .. } => {
            let _ = window.drop_image(image);
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_video_viewport_px(
    screen_bounds: Option<(f64, f64, f64, f64)>,
    viewport_width: f64,
    viewport_height: f64,
    fullscreen: bool,
    titlebar_height: f64,
    scale_factor: f64,
) -> Option<(i32, i32, u32, u32)> {
    if !viewport_width.is_finite()
        || !viewport_height.is_finite()
        || !scale_factor.is_finite()
        || viewport_width <= 0.0
        || viewport_height <= 0.0
        || scale_factor <= 0.0
    {
        return None;
    }
    let top_inset = if fullscreen { 0.0 } else { titlebar_height };
    let expected_h = (viewport_height - top_inset).max(0.0);
    let (x, y, width, height) = match screen_bounds {
        Some((bx, by, bw, bh))
            if bx.is_finite()
                && by.is_finite()
                && bw.is_finite()
                && bh.is_finite()
                && bw > 0.0
                && bh > 0.0
                && ((bx + bw) - viewport_width).abs() <= 1.5
                && ((by + bh) - viewport_height).abs() <= 1.5
                && (by - top_inset).abs() <= 1.5 =>
        {
            (bx, by, bw, bh)
        }
        _ => (0.0, top_inset, viewport_width, expected_h),
    };
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let px_x = (x * scale_factor).round() as i32;
    let px_y = (y * scale_factor).round() as i32;
    let px_right = ((x + width) * scale_factor).round() as i32;
    let px_bottom = ((y + height) * scale_factor).round() as i32;
    let px_w = px_right.saturating_sub(px_x);
    let px_h = px_bottom.saturating_sub(px_y);
    if px_w <= 0 || px_h <= 0 {
        return None;
    }
    Some((px_x, px_y, px_w as u32, px_h as u32))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        HOUSEKEEPING_INTERVAL, HousekeepingDecision, HousekeepingGate,
        resolve_windows_video_viewport_px,
    };

    #[test]
    fn windows_video_viewport_maps_dpi_fullscreen_and_stale_bounds() {
        // 100% DPI windowed with titlebar inset
        assert_eq!(
            resolve_windows_video_viewport_px(
                Some((0.0, 40.0, 1110.0, 665.0)),
                1110.0,
                705.0,
                false,
                40.0,
                1.0,
            ),
            Some((0, 40, 1110, 665))
        );
        // 150% fractional DPI preserves exact bottom alignment with swapchain
        assert_eq!(
            resolve_windows_video_viewport_px(
                Some((0.0, 40.0, 1110.0, 665.0)),
                1110.0,
                705.0,
                false,
                40.0,
                1.5,
            ),
            Some((0, 60, 1665, 998))
        );
        // Stale screen_bounds after resize immediately derives fresh bounds
        assert_eq!(
            resolve_windows_video_viewport_px(
                Some((0.0, 40.0, 1110.0, 665.0)),
                1920.0,
                1080.0,
                true,
                40.0,
                2.0,
            ),
            Some((0, 0, 3840, 2160))
        );
        // Minimized / zero viewport collapses to None
        assert_eq!(
            resolve_windows_video_viewport_px(None, 0.0, 0.0, false, 40.0, 1.0),
            None
        );
    }

    #[test]
    fn housekeeping_gate_throttles_live_video_wakeups_and_coalesces_deferred_timer() {
        let mut gate = HousekeepingGate::new();
        let t0 = Instant::now();

        // First wakeup runs immediately.
        assert_eq!(gate.decide(t0, true), HousekeepingDecision::RunNow);

        // Subsequent 120 fps wakeups defer and schedule only a single coalesced timer.
        assert_eq!(
            gate.decide(t0 + Duration::from_millis(8), true),
            HousekeepingDecision::Defer {
                schedule_after: Some(HOUSEKEEPING_INTERVAL - Duration::from_millis(8)),
            }
        );
        for frame in 2..=40u64 {
            assert_eq!(
                gate.decide(t0 + Duration::from_millis(frame * 8), true),
                HousekeepingDecision::Defer {
                    schedule_after: None,
                }
            );
        }

        // Once ~350ms elapses, housekeeping runs again and resets the window.
        assert_eq!(
            gate.decide(t0 + HOUSEKEEPING_INTERVAL, true),
            HousekeepingDecision::RunNow
        );

        // If a deferred timer wakes slightly early, clearing it allows rescheduling.
        let t1 = t0 + HOUSEKEEPING_INTERVAL;
        assert_eq!(
            gate.decide(t1 + Duration::from_millis(10), true),
            HousekeepingDecision::Defer {
                schedule_after: Some(HOUSEKEEPING_INTERVAL - Duration::from_millis(10)),
            }
        );
        gate.mark_timer_fired();
        assert_eq!(
            gate.decide(t1 + HOUSEKEEPING_INTERVAL - Duration::from_millis(2), true),
            HousekeepingDecision::Defer {
                schedule_after: Some(Duration::from_millis(2)),
            }
        );

        // Without any live session (idle Home), housekeeping runs immediately without throttling.
        assert_eq!(
            gate.decide(t1 + HOUSEKEEPING_INTERVAL - Duration::from_millis(1), false),
            HousekeepingDecision::RunNow
        );
    }

    #[cfg(unix)]
    #[test]
    fn probe_ipc_service_and_gui_control_commands_roundtrip_over_unix_socket() {
        use std::sync::{Arc, Mutex};

        use super::probe_ipc_service;
        use crate::{
            host_service::{
                HostServiceServer, HostServiceSnapshot, IpcEndpoint, PeerSessionInfo,
                ServiceConfig, ServiceRequest, ServiceResponse,
            },
            sharing::HostControlMode,
        };

        let sock_path =
            std::env::temp_dir().join(format!("remoters-gui-ipc-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let endpoint = IpcEndpoint::UnixSocket(sock_path.clone());

        let state = Arc::new(Mutex::new(HostServiceSnapshot {
            protocol_version: 1,
            running: true,
            sharing: true,
            pairing_code: Some("CODE-1111".into()),
            bind_addr: Some("192.168.1.42:47821".into()),
            display_target: Some("Main display".into()),
            control_mode: "collaborative".into(),
            view_only: false,
            privacy_screen: false,
            viewer_count: 1,
            peers: vec![PeerSessionInfo {
                address: "192.168.1.99:50000".into(),
                is_controller: true,
            }],
            ..Default::default()
        }));
        let handler_state = state.clone();
        let server = HostServiceServer::start(
            endpoint.clone(),
            Arc::new(move |req: ServiceRequest| {
                let mut guard = handler_state.lock().unwrap();
                match req {
                    ServiceRequest::GetSnapshot => ServiceResponse::ok_snapshot(guard.clone()),
                    ServiceRequest::SetPrivacyScreen { enabled } => {
                        guard.privacy_screen = enabled;
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::SetControlMode { mode } => {
                        guard.control_mode = mode;
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::RotatePairingCode => {
                        guard.pairing_code = Some("CODE-2222".into());
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::DisconnectPeer { address } => {
                        if let Some(addr) = address {
                            guard.peers.retain(|p| p.address != addr);
                        } else {
                            guard.peers.clear();
                        }
                        guard.viewer_count = guard.peers.len();
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::StopShare => {
                        guard.sharing = false;
                        guard.pairing_code = None;
                        guard.peers.clear();
                        guard.viewer_count = 0;
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::StartShare { config } => {
                        if let Some(cfg) = config {
                            guard.config = cfg;
                        }
                        guard.sharing = true;
                        guard.pairing_code = Some("CODE-3333".into());
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::UpdateConfig { config, .. } => {
                        guard.config = config;
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    ServiceRequest::SyncAccount { storage } => {
                        guard.account_logged_in = storage.session.is_some();
                        guard.account_user = storage.session.map(|s| s.user.username);
                        guard.account_server = Some(storage.server_url);
                        ServiceResponse::ok_snapshot(guard.clone())
                    }
                    _ => ServiceResponse::ok_snapshot(guard.clone()),
                }
            }),
        )
        .expect("start mock host service server");

        let (client, snap) = probe_ipc_service(Some(&endpoint)).expect("connect to mock service");
        assert!(snap.running);
        assert!(snap.sharing);
        assert_eq!(snap.pairing_code.as_deref(), Some("CODE-1111"));

        let snap = client.set_privacy_screen(true).expect("set privacy");
        assert!(snap.privacy_screen);

        let snap = client
            .set_control_mode(HostControlMode::SingleController)
            .expect("set control mode");
        assert_eq!(snap.control_mode_enum(), HostControlMode::SingleController);

        let snap = client.rotate_pairing_code().expect("rotate code");
        assert_eq!(snap.pairing_code.as_deref(), Some("CODE-2222"));

        let snap = client
            .disconnect_peer(Some("192.168.1.99:50000".into()))
            .expect("disconnect peer");
        assert_eq!(snap.viewer_count, 0);
        assert!(snap.peers.is_empty());

        let snap = client.stop_share().expect("stop share");
        assert!(!snap.sharing);

        let snap = client
            .start_share(Some(ServiceConfig {
                bind: Some("192.168.1.42:47821".into()),
                display: Some("primary".into()),
                privacy_screen: true,
                ..Default::default()
            }))
            .expect("start share");
        assert!(snap.sharing);
        assert_eq!(snap.pairing_code.as_deref(), Some("CODE-3333"));

        let snap = client
            .sync_account(remoters_core::account::AccountStorage {
                server_url: "https://sync.example.invalid:2083".into(),
                device_id: "gui-dev".into(),
                session: Some(remoters_core::account::AuthSession {
                    token: "tok-sync".into(),
                    user: remoters_core::account::AccountUser {
                        id: "u1".into(),
                        username: "ytliu".into(),
                        display_name: None,
                        role: "admin".into(),
                        totp_enabled: false,
                        created_at_unix_ms: 1_700_000_000_000,
                    },
                    expires_at_unix_ms: Some(1_900_000_000_000),
                }),
            })
            .expect("sync account");
        assert!(snap.account_logged_in);
        assert_eq!(snap.account_user.as_deref(), Some("ytliu"));
        assert_eq!(
            snap.account_server.as_deref(),
            Some("https://sync.example.invalid:2083")
        );

        server.stop();
        let _ = std::fs::remove_file(&sock_path);
    }
}
