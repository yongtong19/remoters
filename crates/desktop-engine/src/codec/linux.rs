//! GPUI-free Linux codec placeholder (full Linux Blade/Vulkan path stays in `crates/desktop`).

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32},
};

use anyhow::{Result, bail};
use remoters_core::{
    session::{CursorShape, CursorUpdate},
    video::{AccessUnit, Format, ReceivedFrame},
};
use tokio::sync::mpsc;

use crate::platform::VideoFrame;

pub struct CursorDetector;

impl CursorDetector {
    pub fn new() -> Self {
        Self
    }

    pub fn poll(&self) -> CursorUpdate {
        CursorUpdate::new(CursorShape::Arrow)
    }
}

pub struct Encoder {
    pub units: mpsc::Receiver<Result<AccessUnit>>,
    pub format: Format,
}

impl Encoder {
    pub fn start_with_display(
        _display_id: u32,
        _format: Format,
        _initial_bitrate_bps: u32,
        _bitrate_override: Arc<AtomicU32>,
        _embed_cursor: Arc<AtomicBool>,
    ) -> Result<Self> {
        bail!("Linux encoder is not wired in remoters-desktop-engine yet.")
    }
}

pub struct Decoder;

impl Decoder {
    pub fn with_format(_format: Format) -> Self {
        Self
    }

    pub fn decode(&mut self, _frame: &ReceivedFrame) -> Result<Option<VideoFrame>> {
        bail!("Linux decoder is not wired in remoters-desktop-engine yet.")
    }
}

pub fn probe_av1_encoder() -> bool {
    false
}
pub fn probe_av1_decoder() -> bool {
    false
}
pub fn probe_hevc_encoder() -> bool {
    false
}
pub fn probe_hevc_decoder() -> bool {
    false
}
pub fn probe_hdr_encoder() -> bool {
    false
}
