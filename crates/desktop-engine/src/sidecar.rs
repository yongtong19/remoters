//! Cross-platform Sidecar (wireless extended display) controller, geometry helpers,
//! and host virtual-display lifecycle tracking.

use std::fmt;

use anyhow::Result;
use remoters_core::kvm::{KvmControlMessage, ScreenEdge, SidecarDisplaySpec};

use crate::platform::{self, display};

/// Resolution mode selected in the Sidecar UI.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SidecarResolutionMode {
    #[default]
    MatchLocal,
    Fhd1080p,
    Qhd1440p,
    Uhd4k,
}

impl SidecarResolutionMode {
    #[allow(dead_code)]
    pub const ALL: [Self; 4] = [
        Self::MatchLocal,
        Self::Fhd1080p,
        Self::Qhd1440p,
        Self::Uhd4k,
    ];

    pub fn resolve_spec(self, placement: ScreenEdge) -> SidecarDisplaySpec {
        let local = detect_local_sidecar_spec(placement);
        match self {
            Self::MatchLocal => local,
            Self::Fhd1080p => SidecarDisplaySpec::sanitized(
                1920,
                1080,
                local.scale_factor_x100,
                local.refresh_hz,
                placement,
            )
            .unwrap_or(local),
            Self::Qhd1440p => SidecarDisplaySpec::sanitized(
                2560,
                1440,
                local.scale_factor_x100,
                local.refresh_hz,
                placement,
            )
            .unwrap_or(local),
            Self::Uhd4k => SidecarDisplaySpec::sanitized(
                3840,
                2160,
                local.scale_factor_x100,
                local.refresh_hz,
                placement,
            )
            .unwrap_or(local),
        }
    }
}

/// Detects the local primary display's dimensions, scale factor, and refresh rate for
/// requesting a matching wireless extended display on a remote host.
pub fn detect_local_sidecar_spec(placement: ScreenEdge) -> SidecarDisplaySpec {
    let fallback = SidecarDisplaySpec {
        width: 1920,
        height: 1080,
        scale_factor_x100: 100,
        refresh_hz: 60,
        placement,
    };

    let (width, height, refresh_hz) = match display::local_display_preference() {
        Some(pref) => (
            u32::from(pref.width),
            u32::from(pref.height),
            pref.frames_per_second,
        ),
        None => (fallback.width, fallback.height, fallback.refresh_hz),
    };

    let scale_factor_x100 = platform::primary_monitor()
        .ok()
        .and_then(|monitor| monitor.scale_factor().ok())
        .filter(|scale| scale.is_finite() && *scale >= 0.5 && *scale <= 4.0)
        .map(|scale| (scale * 100.0).round() as u16)
        .unwrap_or(100);

    SidecarDisplaySpec::sanitized(width, height, scale_factor_x100, refresh_hz, placement)
        .unwrap_or(fallback)
}

/// Converts a `SidecarDisplaySpec` into a `platform::display::VirtualSpec` for virtual
/// display creation on Windows (SudoVDA), macOS (CGVirtualDisplay), or Linux (`xrandr`/`gdctl`).
pub fn virtual_spec_from_sidecar(spec: SidecarDisplaySpec) -> Result<display::VirtualSpec> {
    spec.validate()?;
    display::VirtualSpec::sanitized(spec.width, spec.height, u32::from(spec.refresh_hz))
}

/// Client-side state for an active or pending Sidecar wireless extended display session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SidecarPhase {
    /// Connected to host and waiting for `SidecarAck` after sending `SidecarRequest`.
    Requesting,
    /// Host created and switched to the requested virtual display.
    Active { display_id: String },
    /// Host rejected or could not create the virtual display.
    Rejected { reason: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SidecarSessionState {
    pub spec: SidecarDisplaySpec,
    pub phase: SidecarPhase,
    pub borderless_fullscreen: bool,
    pub request_sent: bool,
}

impl SidecarSessionState {
    pub fn new(spec: SidecarDisplaySpec, borderless_fullscreen: bool) -> Self {
        Self {
            spec,
            phase: SidecarPhase::Requesting,
            borderless_fullscreen,
            request_sent: false,
        }
    }

    #[allow(dead_code)]
    pub fn is_active(&self) -> bool {
        matches!(self.phase, SidecarPhase::Active { .. })
    }

    pub fn apply_ack(&mut self, ok: bool, display_id: Option<String>, message: Option<String>) {
        if ok {
            self.phase = SidecarPhase::Active {
                display_id: display_id.unwrap_or_else(|| "virtual".to_owned()),
            };
        } else {
            self.phase = SidecarPhase::Rejected {
                reason: message
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or_else(|| "Host rejected Sidecar display request.".to_owned()),
            };
        }
    }
}

/// Active Sidecar display ownership record on the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSidecarGrant {
    pub owner_peer_id: u64,
    pub display_id: String,
    pub previous_display_id: String,
    pub spec: SidecarDisplaySpec,
}

/// Pure, testable host-side Sidecar virtual display ownership state machine.
/// Guarantees that:
/// - A single peer owns any Sidecar virtual display at a time (another peer cannot hijack it).
/// - Requesting an updated geometry from the same peer replaces the old virtual display cleanly.
/// - Disconnecting the owner peer (or tearing down the host) ALWAYS drops the virtual display
///   handle `T` and returns the previous display ID to restore, preventing orphan ghost displays.
pub struct SidecarHostTracker<T = display::VirtualDisplay> {
    active: Option<(HostSidecarGrant, T)>,
}

impl<T> Default for SidecarHostTracker<T> {
    fn default() -> Self {
        Self { active: None }
    }
}

impl<T> fmt::Debug for SidecarHostTracker<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SidecarHostTracker")
            .field("active", &self.active.as_ref().map(|(grant, _)| grant))
            .finish()
    }
}

/// Action returned when a peer disconnects from the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SidecarTeardownOutcome {
    pub removed_display_id: String,
    pub restore_display_id: String,
}

impl<T> SidecarHostTracker<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_grant(&self) -> Option<&HostSidecarGrant> {
        self.active.as_ref().map(|(grant, _)| grant)
    }

    #[allow(dead_code)]
    pub fn active_display_id(&self) -> Option<&str> {
        self.active
            .as_ref()
            .map(|(grant, _)| grant.display_id.as_str())
    }

    /// Validates whether `peer_id` is allowed to activate or replace a Sidecar display.
    pub fn authorize_request(
        &self,
        peer_id: u64,
        allow_control: bool,
        spec: &SidecarDisplaySpec,
    ) -> Result<(), String> {
        if !allow_control {
            return Err("Sidecar extended display is disabled in view-only mode.".to_owned());
        }
        if let Err(err) = spec.validate() {
            return Err(format!("Invalid Sidecar display specification: {err}"));
        }
        if let Some((grant, _)) = &self.active
            && grant.owner_peer_id != peer_id
        {
            return Err(
                "Another Sidecar viewer already owns the active wireless display.".to_owned(),
            );
        }
        Ok(())
    }

    /// Installs a newly created virtual display handle `handle` for `peer_id`, dropping any
    /// previous Sidecar display owned by that peer and returning the `SidecarAck` to send.
    pub fn activate(
        &mut self,
        peer_id: u64,
        display_id: String,
        current_display_id: String,
        spec: SidecarDisplaySpec,
        handle: T,
    ) -> KvmControlMessage {
        let previous_display_id = self
            .active
            .take()
            .map(|(prev_grant, _old_handle)| prev_grant.previous_display_id)
            .unwrap_or(current_display_id);
        let grant = HostSidecarGrant {
            owner_peer_id: peer_id,
            display_id: display_id.clone(),
            previous_display_id,
            spec,
        };
        self.active = Some((grant, handle));
        KvmControlMessage::SidecarAck {
            ok: true,
            display_id: Some(display_id),
            message: None,
        }
    }

    /// Releases the Sidecar virtual display if it was owned by `peer_id`.
    /// Dropping the stored handle immediately tears down the OS virtual display.
    pub fn on_peer_disconnected(&mut self, peer_id: u64) -> Option<SidecarTeardownOutcome> {
        if self
            .active
            .as_ref()
            .is_some_and(|(grant, _)| grant.owner_peer_id == peer_id)
        {
            let (grant, handle) = self.active.take()?;
            drop(handle);
            Some(SidecarTeardownOutcome {
                removed_display_id: grant.display_id,
                restore_display_id: grant.previous_display_id,
            })
        } else {
            None
        }
    }

    /// Tears down any active Sidecar virtual display (called on host stop / broadcast teardown).
    pub fn teardown_all(&mut self) -> Option<SidecarTeardownOutcome> {
        let (grant, handle) = self.active.take()?;
        drop(handle);
        Some(SidecarTeardownOutcome {
            removed_display_id: grant.display_id,
            restore_display_id: grant.previous_display_id,
        })
    }
}

/// Maps a local viewport pointer/touch/stylus position into clamped normalized coordinates
/// `(0.0..=1.0, 0.0..=1.0)` respecting the Sidecar display aspect ratio (letterboxing if
/// the local window aspect differs from the Sidecar virtual display).
#[allow(dead_code)]
pub fn map_sidecar_pointer_to_normalized(
    x: f32,
    y: f32,
    viewport_width: f32,
    viewport_height: f32,
    spec: SidecarDisplaySpec,
) -> Option<(f32, f32)> {
    if !x.is_finite()
        || !y.is_finite()
        || !viewport_width.is_finite()
        || !viewport_height.is_finite()
        || viewport_width <= 0.0
        || viewport_height <= 0.0
        || spec.width == 0
        || spec.height == 0
    {
        return None;
    }
    let display_aspect = spec.width as f32 / spec.height as f32;
    let view_aspect = viewport_width / viewport_height;
    let (draw_w, draw_h, off_x, off_y) = if view_aspect > display_aspect {
        let h = viewport_height;
        let w = h * display_aspect;
        (w, h, (viewport_width - w) * 0.5, 0.0)
    } else {
        let w = viewport_width;
        let h = w / display_aspect;
        (w, h, 0.0, (viewport_height - h) * 0.5)
    };
    let nx = ((x - off_x) / draw_w).clamp(0.0, 1.0);
    let ny = ((y - off_y) / draw_h).clamp(0.0, 1.0);
    Some((nx, ny))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn sample_spec(placement: ScreenEdge) -> SidecarDisplaySpec {
        SidecarDisplaySpec {
            width: 2560,
            height: 1600,
            scale_factor_x100: 200,
            refresh_hz: 60,
            placement,
        }
    }

    #[test]
    fn host_tracker_drops_virtual_display_on_owner_disconnect() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut tracker = SidecarHostTracker::<DropCounter>::new();
        let spec = sample_spec(ScreenEdge::Right);

        assert!(tracker.authorize_request(1, false, &spec).is_err());
        assert!(tracker.authorize_request(1, true, &spec).is_ok());

        let ack = tracker.activate(
            1,
            "virtual-42".to_owned(),
            "primary-1".to_owned(),
            spec,
            DropCounter(drops.clone()),
        );
        assert_eq!(
            ack,
            KvmControlMessage::SidecarAck {
                ok: true,
                display_id: Some("virtual-42".to_owned()),
                message: None,
            }
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        // Peer 2 cannot hijack peer 1's active Sidecar virtual display.
        assert!(tracker.authorize_request(2, true, &spec).is_err());

        // Disconnecting non-owner peer 2 keeps the virtual display alive.
        assert!(tracker.on_peer_disconnected(2).is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        // Same owner replacing geometry drops the previous virtual display immediately
        // while preserving the original physical `previous_display_id`.
        let new_spec = SidecarDisplaySpec {
            width: 1920,
            height: 1080,
            ..spec
        };
        assert!(tracker.authorize_request(1, true, &new_spec).is_ok());
        tracker.activate(
            1,
            "virtual-43".to_owned(),
            "virtual-42".to_owned(),
            new_spec,
            DropCounter(drops.clone()),
        );
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            tracker
                .active_grant()
                .map(|g| g.previous_display_id.as_str()),
            Some("primary-1")
        );

        // Owner disconnect tears down the virtual display and returns restore display ID.
        let outcome = tracker
            .on_peer_disconnected(1)
            .expect("owner disconnect must tear down virtual display");
        assert_eq!(outcome.removed_display_id, "virtual-43");
        assert_eq!(outcome.restore_display_id, "primary-1");
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert!(tracker.active_grant().is_none());
    }

    #[test]
    fn host_tracker_teardown_all_prevents_orphan_display() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut tracker = SidecarHostTracker::<DropCounter>::new();
        tracker.activate(
            7,
            "virtual-99".to_owned(),
            "primary-0".to_owned(),
            sample_spec(ScreenEdge::Left),
            DropCounter(drops.clone()),
        );
        let outcome = tracker.teardown_all().unwrap();
        assert_eq!(outcome.removed_display_id, "virtual-99");
        assert_eq!(outcome.restore_display_id, "primary-0");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sidecar_pointer_mapping_handles_aspect_and_clamping() {
        let spec = SidecarDisplaySpec {
            width: 1920,
            height: 1080,
            scale_factor_x100: 100,
            refresh_hz: 60,
            placement: ScreenEdge::Right,
        };
        // Exact 16:9 match
        let center = map_sidecar_pointer_to_normalized(960.0, 540.0, 1920.0, 1080.0, spec).unwrap();
        assert!((center.0 - 0.5).abs() < 1e-5);
        assert!((center.1 - 0.5).abs() < 1e-5);

        // Ultrawide viewport pillarboxed: 2560x1080 -> draw area is 1920x1080 at x=[320..2240]
        let left_edge =
            map_sidecar_pointer_to_normalized(320.0, 540.0, 2560.0, 1080.0, spec).unwrap();
        assert!((left_edge.0 - 0.0).abs() < 1e-5);
        assert!((left_edge.1 - 0.5).abs() < 1e-5);

        let right_edge =
            map_sidecar_pointer_to_normalized(2240.0, 1080.0, 2560.0, 1080.0, spec).unwrap();
        assert!((right_edge.0 - 1.0).abs() < 1e-5);
        assert!((right_edge.1 - 1.0).abs() < 1e-5);

        // Out-of-bounds clamps cleanly
        let clamped =
            map_sidecar_pointer_to_normalized(-50.0, 5000.0, 1920.0, 1080.0, spec).unwrap();
        assert_eq!(clamped, (0.0, 1.0));
        assert!(map_sidecar_pointer_to_normalized(f32::NAN, 0.0, 1920.0, 1080.0, spec).is_none());
    }

    #[test]
    fn client_session_state_transitions_on_ack() {
        let mut state = SidecarSessionState::new(sample_spec(ScreenEdge::Bottom), true);
        assert!(!state.is_active());
        state.apply_ack(true, Some("vdisp-1".to_owned()), None);
        assert!(state.is_active());
        assert_eq!(
            state.phase,
            SidecarPhase::Active {
                display_id: "vdisp-1".to_owned()
            }
        );

        let mut rejected = SidecarSessionState::new(sample_spec(ScreenEdge::Top), true);
        rejected.apply_ack(false, None, Some("SudoVDA not installed".to_owned()));
        assert!(!rejected.is_active());
        assert_eq!(
            rejected.phase,
            SidecarPhase::Rejected {
                reason: "SudoVDA not installed".to_owned()
            }
        );
    }
}
