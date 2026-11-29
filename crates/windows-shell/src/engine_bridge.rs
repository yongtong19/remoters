//! Pure-Rust engine bridge trait matching `crates/desktop-engine`'s `DesktopEngine` API.
//!
//! Because `crates/windows-shell` is 100% pure Rust (`windows = "0.61"`), on Windows it links
//! directly against `crates/desktop-engine` with **zero C-ABI marshaling overhead**.
//! While developing standalone (before workspace integration into root `Cargo.toml`),
//! [`FixtureEngineBridge`] implements the exact trait contract so all UI fixtures, DirectComposition
//! video layering, Coherence HWNDs, and unit tests build and verify immediately.

use std::ffi::c_void;

use crate::cli::{LocaleId, ThemeMode};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameSource {
    Live,
    Rewind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug)]
pub enum EngineEventKind {
    SessionVideoFrameReady,
    ReplayRewindFrameReady,
    CoherenceWindowsUpdated,
    SessionTelemetryUpdated,
    HostApprovalsChanged,
    ServiceSnapshotUpdated,
    Other(u32),
}

#[derive(Clone, Debug)]
pub struct EngineEvent {
    pub seq: u64,
    pub kind: EngineEventKind,
    pub session_id: u64,
    pub payload_json: Option<String>,
}

/// Zero-copy GPU or CPU video frame acquired from `desktop-engine`.
/// On Windows hardware decode, `d3d11_texture` holds a COM-retained `ID3D11Texture2D`
/// directly on the shell's shared `ID3D11Device` (zero copies, zero cross-device sync).
pub struct AcquiredVideoFrame {
    pub session_id: u64,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub is_hdr: bool,
    pub source: FrameSource,
    #[cfg(target_os = "windows")]
    pub d3d11_texture: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub cpu_bgra: Option<(Vec<u8>, u32)>,
}

pub type UiWakeCallback = Box<dyn Fn() + Send + Sync + 'static>;
pub type VideoWakeCallback = Box<dyn Fn(u64, FrameSource) + Send + Sync + 'static>;

/// Pure-Rust boundary consumed by `MainWindow`, `VideoLayer`, and `CoherenceWindowManager`.
/// Plugging `desktop_engine::DesktopEngine` into this trait requires zero FFI or C-ABI code.
pub trait EngineBridge: Send + Sync {
    fn is_live_engine(&self) -> bool {
        false
    }

    /// Registers caller's `ID3D11Device*` + separate UI wake & zero-alloc direct video wake callbacks.
    fn start(
        &self,
        _config_dir: Option<&str>,
        _d3d11_device_raw: *mut c_void,
        _ui_wake: UiWakeCallback,
        _video_wake: VideoWakeCallback,
    ) {
    }

    /// Silences callbacks and shuts down Tokio runtime / workers cleanly.
    fn shutdown(&self) {}

    /// Non-blocking UI event poll (drained on Win32 UI thread).
    fn poll_event(&self) -> Option<EngineEvent> {
        None
    }

    /// Zero-copy latest video/rewind frame acquisition (called directly from dedicated `VideoPresentThread`).
    fn acquire_video_frame(
        &self,
        _session_id: u64,
        _last_seen_seq: u64,
        _source: FrameSource,
    ) -> Option<AcquiredVideoFrame> {
        None
    }

    fn set_theme(&self, _theme: ThemeMode) {}
    fn set_locale(&self, _locale: LocaleId) {}

    // Input (x, y normalized 0..=65535; vk_code = Win32 VK_*)
    fn send_pointer_move(&self, _session_id: u64, _x: u16, _y: u16) {}
    fn send_pointer_button(
        &self,
        _session_id: u64,
        _x: u16,
        _y: u16,
        _button: MouseButton,
        _down: bool,
    ) {
    }
    fn send_key(&self, _session_id: u64, _vk_code: u16, _down: bool) {}
    fn send_text_input(&self, _session_id: u64, _utf8: &str) {}
    fn send_scroll(&self, _session_id: u64, _x: u16, _y: u16, _vertical: i16, _horizontal: i16) {}
    fn send_release_all(&self, _session_id: u64) {}
    fn send_files(
        &self,
        _session_id: u64,
        _paths: &[String],
        _coherence_window_id: u64,
        _drop_point: Option<(f32, f32)>,
    ) {
    }

    // Session Control Center toggles
    fn set_audio_muted(&self, _session_id: u64, _muted: bool) {}
    fn set_mic_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn set_remote_privacy(&self, _session_id: u64, _enabled: bool) {}
    fn set_static_rgb_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn set_coherence_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn coherence_close_window(&self, _session_id: u64, _window_id: u64) {}
    fn rewind_enter(&self, _session_id: u64) {}
    fn rewind_exit(&self, _session_id: u64) {}
    fn rewind_set_playing(&self, _session_id: u64, _playing: bool) {}
    fn respond_approval(&self, _request_id: &str, _approved: bool, _view_only: bool) {}
}

/// Standalone no-op/fixture implementation used during `--ui-fixture` preview and standalone builds.
#[derive(Default)]
pub struct FixtureEngineBridge;

impl EngineBridge for FixtureEngineBridge {}
