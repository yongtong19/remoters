//! Compressed video formats and Annex B access units.
mod annex_b;
pub mod obu;

use std::sync::Arc;

use anyhow::{Result, ensure};
use bytes::Bytes;

pub(crate) use annex_b::inspect;
pub use annex_b::{AnnexBReader, access_units, nal_units};

/// Maximum capture dimensions for either landscape or portrait displays.
pub const MAX_LONG_EDGE: u32 = 3840;
pub const MAX_SHORT_EDGE: u32 = 2160;
/// Maximum supported stream frame rate (covers 4K 160Hz, 2K 240Hz, 1080p 320/360Hz dual-mode monitors).
pub const MAX_FPS: u16 = 360;
pub const MAX_ACCESS_UNIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Codec {
    H264 = 1,
    Hevc = 2,
    Av1 = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Format {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub frames_per_second: u16,
    pub hdr: bool,
}

impl Format {
    pub fn is_valid(self) -> bool {
        Self::supports_dimensions(self.width.into(), self.height.into())
            && (1..=MAX_FPS).contains(&self.frames_per_second)
    }

    pub fn validate(self) -> Result<()> {
        ensure!(self.is_valid(), "Unsupported video format.");
        Ok(())
    }

    pub fn supports_dimensions(width: u32, height: u32) -> bool {
        (2..=MAX_SHORT_EDGE).contains(&width.min(height))
            && width.max(height) <= MAX_LONG_EDGE
            && width.is_multiple_of(2)
            && height.is_multiple_of(2)
    }
}

/// One Annex B access unit in decode order. A random-access unit must carry
/// its parameter sets so the decoder can start or recover at that unit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessUnit {
    pub sequence: u64,
    pub rfi_recovery: bool,
    bytes: Bytes,
    random_access: bool,
    rtp_timestamp: Option<u64>,
    host_latency_us: u32,
}

impl AccessUnit {
    pub fn from_annex_b(codec: Codec, sequence: u64, bytes: Bytes) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_ACCESS_UNIT,
            "Invalid video access unit length."
        );
        let random_access = annex_b::inspect(codec, &bytes)?;
        Ok(Self {
            sequence,
            rfi_recovery: false,
            bytes,
            random_access,
            rtp_timestamp: None,
            host_latency_us: 0,
        })
    }

    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Marks an access unit as an RFI (Reference Frame Invalidation) recovery P-frame
    /// referencing an older confirmed reference frame so the viewer can resynchronize
    /// without waiting for a full IDR keyframe.
    pub fn with_rfi_recovery(mut self, rfi_recovery: bool) -> Self {
        self.rfi_recovery = rfi_recovery;
        self
    }

    pub fn is_rfi_recovery(&self) -> bool {
        self.rfi_recovery
    }

    /// Marks an access unit with a capture-based timestamp in the 90 kHz video clock.
    pub fn with_rtp_timestamp(mut self, timestamp: u64) -> Self {
        self.rtp_timestamp = Some(timestamp);
        self
    }

    pub(crate) fn rtp_timestamp(&self) -> Option<u64> {
        self.rtp_timestamp
    }

    /// Marks an access unit with host-side capture/encode processing time in microseconds.
    pub fn with_host_latency_us(mut self, host_latency_us: u32) -> Self {
        self.host_latency_us = host_latency_us;
        self
    }

    pub fn host_latency_us(&self) -> u32 {
        self.host_latency_us
    }

    pub fn is_random_access(&self) -> bool {
        self.random_access
    }
}

/// Reassembled video as delivered by the session transport. Timestamps use the RTP 90 kHz
/// video clock and have a session-specific origin.
pub struct ReceivedFrame {
    pub codec: Codec,
    pub hdr: bool,
    pub rtp_timestamp: u64,
    pub host_latency_us: u32,
    pub rfi_recovery: bool,
    pub bytes: Arc<[u8]>,
}

#[cfg(test)]
mod tests {
    use super::{Codec, Format, MAX_FPS};

    #[test]
    fn format_accepts_dual_mode_high_refresh_rates_and_rejects_out_of_range() {
        for (width, height, fps) in [
            (3840, 2160, 160),
            (2560, 1440, 240),
            (1920, 1080, 320),
            (1920, 1080, 360),
            (3840, 2160, MAX_FPS),
            (1920, 1080, 1),
        ] {
            let format = Format {
                codec: Codec::Hevc,
                width,
                height,
                frames_per_second: fps,
                hdr: false,
            };
            assert!(format.is_valid(), "{width}x{height}@{fps} should be valid");
            assert!(format.validate().is_ok());
        }

        for invalid_fps in [0, 361, MAX_FPS + 1, u16::MAX] {
            let format = Format {
                codec: Codec::Hevc,
                width: 1920,
                height: 1080,
                frames_per_second: invalid_fps,
                hdr: false,
            };
            assert!(!format.is_valid(), "fps {invalid_fps} must be rejected");
            assert!(format.validate().is_err());
        }
    }
}
