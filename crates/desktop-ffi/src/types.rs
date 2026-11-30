use std::ffi::{c_char, c_void};

use remoters_desktop_engine::{
    events::{AgentOutputCallbackFn, VideoWakeCallbackFn, WakeCallbackFn},
    video::StaticPatchRect,
};

pub const REMOTERS_DESKTOP_ABI_VERSION: u32 = 1;

pub type RemotersStatus = i32;

pub const REMOTERS_OK: RemotersStatus = 0;
pub const REMOTERS_ERR_INVALID_ARG: RemotersStatus = 1;
pub const REMOTERS_ERR_NULL_POINTER: RemotersStatus = 2;
pub const REMOTERS_ERR_INVALID_UTF8: RemotersStatus = 3;
pub const REMOTERS_ERR_ABI_MISMATCH: RemotersStatus = 4;
pub const REMOTERS_ERR_NOT_FOUND: RemotersStatus = 5;
pub const REMOTERS_ERR_INVALID_STATE: RemotersStatus = 6;
pub const REMOTERS_ERR_NOT_SUPPORTED: RemotersStatus = 7;
pub const REMOTERS_ERR_IO: RemotersStatus = 8;
pub const REMOTERS_ERR_NETWORK: RemotersStatus = 9;
pub const REMOTERS_ERR_AUTH: RemotersStatus = 10;
pub const REMOTERS_ERR_TOTP_REQUIRED: RemotersStatus = 11;
pub const REMOTERS_ERR_PERMISSION_DENIED: RemotersStatus = 12;
pub const REMOTERS_ERR_BUSY: RemotersStatus = 13;
pub const REMOTERS_ERR_INTERNAL: RemotersStatus = 14;
pub const REMOTERS_ERR_PANIC: RemotersStatus = 15;

pub type RemotersThemePreference = u32;
pub type RemotersControlMode = u32;
pub type RemotersFramePacing = u8;
pub type RemotersMouseButton = u8;
pub type RemotersClipboardImageFormat = u8;
pub type RemotersAgentOutputCallback = AgentOutputCallbackFn;

pub const REMOTERS_EVENT_AGENT_MACHINES_UPDATED: u32 = 600;
pub const REMOTERS_EVENT_AGENT_TERMINALS_UPDATED: u32 = 601;
pub const REMOTERS_EVENT_AGENT_NOTIFICATION: u32 = 602;
pub const REMOTERS_EVENT_AGENT_ATTACH_STATE: u32 = 603;
pub const REMOTERS_EVENT_AGENT_FILE_PUT_RESULT: u32 = 604;

/// Opaque engine handle exposed across C-ABI.
pub struct RemotersEngine {
    pub(crate) inner: remoters_desktop_engine::DesktopEngine,
}

#[repr(C)]
pub struct RemotersEngineConfig {
    pub abi_version: u32,
    pub config_dir: *const c_char,
    pub account_server_url: *const c_char,
    pub debug_log_path: *const c_char,
    pub wake_callback: Option<WakeCallbackFn>,
    pub wake_user_data: *mut c_void,
    pub video_wake_callback: Option<VideoWakeCallbackFn>,
    pub video_wake_user_data: *mut c_void,
    pub d3d11_device: *mut c_void,
}

impl Default for RemotersEngineConfig {
    fn default() -> Self {
        Self {
            abi_version: REMOTERS_DESKTOP_ABI_VERSION,
            config_dir: std::ptr::null(),
            account_server_url: std::ptr::null(),
            debug_log_path: std::ptr::null(),
            wake_callback: None,
            wake_user_data: std::ptr::null_mut(),
            video_wake_callback: None,
            video_wake_user_data: std::ptr::null_mut(),
            d3d11_device: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub struct RemotersEvent {
    pub seq: u64,
    pub kind: u32,
    pub session_id: u64,
    pub payload_json: *mut c_char,
}

impl Default for RemotersEvent {
    fn default() -> Self {
        Self {
            seq: 0,
            kind: 0,
            session_id: 0,
            payload_json: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub struct RemotersVideoFrame {
    pub session_id: u64,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub surface_kind: u32,
    pub frame_source: u32,
    pub color_space: u32,
    pub pixel_format: u32,
    pub is_hdr: bool,
    pub is_sdr_8bit: bool,
    pub timestamp_us: u64,
    pub native_surface: *mut c_void,
    pub native_aux_handle: *mut c_void,
    pub cpu_bgra_data: *const u8,
    pub cpu_bgra_len: usize,
    pub cpu_bgra_stride: u32,
    pub _rust_owner: *mut c_void,
}

impl Default for RemotersVideoFrame {
    fn default() -> Self {
        Self {
            session_id: 0,
            frame_seq: 0,
            width: 0,
            height: 0,
            surface_kind: 0,
            frame_source: 0,
            color_space: 0,
            pixel_format: 0,
            is_hdr: false,
            is_sdr_8bit: false,
            timestamp_us: 0,
            native_surface: std::ptr::null_mut(),
            native_aux_handle: std::ptr::null_mut(),
            cpu_bgra_data: std::ptr::null(),
            cpu_bgra_len: 0,
            cpu_bgra_stride: 0,
            _rust_owner: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub struct RemotersStaticOverlayFrame {
    pub session_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub stride_bytes: u32,
    pub bgra_data: *const u8,
    pub bgra_len: usize,
    pub dirty_rects: *const StaticPatchRect,
    pub dirty_rect_count: usize,
    pub _rust_owner: *mut c_void,
}

impl Default for RemotersStaticOverlayFrame {
    fn default() -> Self {
        Self {
            session_id: 0,
            generation: 0,
            width: 0,
            height: 0,
            stride_bytes: 0,
            bgra_data: std::ptr::null(),
            bgra_len: 0,
            dirty_rects: std::ptr::null(),
            dirty_rect_count: 0,
            _rust_owner: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RemotersGamepadInput {
    pub slot: u8,
    pub connected: bool,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}
