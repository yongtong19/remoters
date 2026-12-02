use anyhow::{Context, Result, bail, ensure};

use crate::{
    session::delay_cc::DelayFeedback,
    video::{Codec, Format, MAX_FPS, MAX_LONG_EDGE, MAX_SHORT_EDGE},
};

pub(super) const HELLO_SIZE: usize = 37;
pub(super) const INPUT_SIZE: usize = 24;
pub(super) const FRAME_HEADER: usize = 20;
pub(super) const KEYFRAME_REQUEST: u8 = 0;
pub(super) const BITRATE_REQUEST: u8 = 1;
pub(super) const INPUT_REQUEST: u8 = 2;
pub(super) const FEC_FEEDBACK: u8 = 3;
pub(super) const FEC_FEEDBACK_SIZE: usize = 8;
pub(super) const DELAY_FEEDBACK: u8 = 4;
pub(super) const DELAY_FEEDBACK_SIZE: usize = 13;
pub(super) const RFI_REQUEST: u8 = 5;
pub(super) const RFI_REQUEST_SIZE: usize = 16;
/// Bit 31 of the uni-stream `host_latency_us` header word marks an RFI recovery frame.
pub(super) const RFI_STREAM_LATENCY_FLAG: u32 = 1 << 31;
/// Bits 29..30 of `host_latency_us` carry an optional codec tag for dynamic format switches:
/// `0 = inherit negotiated codec`, `1 = H264`, `2 = HEVC`, `3 = AV1`.
const FRAME_META_CODEC_SHIFT: u32 = 29;
const FRAME_META_CODEC_MASK: u32 = 0b11 << FRAME_META_CODEC_SHIFT;
/// Bit 28 of `host_latency_us` carries the frame HDR flag when codec tag != 0.
const FRAME_META_HDR_FLAG: u32 = 1 << 28;
/// Lower 28 bits (0..=268_435_455 us, ~268 s) hold actual host capture-to-send latency.
const FRAME_LATENCY_VALUE_MASK: u32 = (1 << 28) - 1;
const MIN_FPS_CAP: u16 = 30;
const MAX_FPS_CAP: u16 = MAX_FPS;
const MIN_BITRATE_MBPS: u16 = 5;
const MAX_BITRATE_MBPS: u16 = 150;
const STREAM_FLAG_HDR: u8 = 1 << 0;
const STREAM_FLAG_INPUT_ONLY: u8 = 1 << 1;
const STREAM_FLAGS_ALL: u8 = STREAM_FLAG_HDR | STREAM_FLAG_INPUT_ONLY;

pub(super) const INPUT_ONLY_PLACEHOLDER_FORMAT: Format = Format {
    codec: Codec::H264,
    width: 2,
    height: 2,
    frames_per_second: 1,
    hdr: false,
};

pub const CODEC_BIT_H264: u8 = 1;
pub const CODEC_BIT_HEVC: u8 = 2;
pub const CODEC_BIT_AV1: u8 = 4;
const ALL_CODEC_BITS: u8 = CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1;

/// Optional trailing handshake reply extension tag advertising host capabilities (`u64` BE).
/// Legacy v0.3.0 viewers stop reading right after `UdpVideoOffer` and ignore this cleanly.
pub(super) const HANDSHAKE_CAPS_MAGIC: u8 = 0x02;
pub(super) const HANDSHAKE_CAPS_SIZE: usize = 9;
/// Capability flag: peer supports adaptive LZ4 auxiliary streams (`AUX_CLIPBOARD_LZ4 = 14`,
/// `AUX_FILE_BATCH_LZ4 = 15`).
pub const CAP_AUX_LZ4: u64 = 1 << 0;
// Bit 1 (`1 << 1`) is reserved for `CAP_AUX_AGENT` on 0.5+.
/// Capability flag: peer supports seamless mid-session codec/HDR switches tagged in frame metadata.
pub const CAP_DYNAMIC_FORMAT: u64 = 1 << 2;
/// Capability mask advertised by this build.
pub(super) const LOCAL_AUX_CAPABILITIES: u64 = CAP_AUX_LZ4 | CAP_DYNAMIC_FORMAT;

pub(super) fn encode_frame_latency_meta(
    host_latency_us: u32,
    codec: Codec,
    hdr: bool,
    tag_format: bool,
) -> u32 {
    let latency = host_latency_us.min(FRAME_LATENCY_VALUE_MASK);
    if !tag_format {
        return latency;
    }
    let codec_bits = match codec {
        Codec::H264 => 1u32,
        Codec::Hevc => 2u32,
        Codec::Av1 => 3u32,
    } << FRAME_META_CODEC_SHIFT;
    let hdr_bit = if hdr { FRAME_META_HDR_FLAG } else { 0 };
    latency | codec_bits | hdr_bit
}

pub(super) fn decode_frame_latency_meta(
    raw: u32,
    default_codec: Codec,
    default_hdr: bool,
) -> (u32, Codec, bool) {
    let latency_us = raw & FRAME_LATENCY_VALUE_MASK;
    let codec = match (raw & FRAME_META_CODEC_MASK) >> FRAME_META_CODEC_SHIFT {
        1 => Codec::H264,
        2 => Codec::Hevc,
        3 => Codec::Av1,
        _ => return (latency_us, default_codec, default_hdr),
    };
    let hdr = (raw & FRAME_META_HDR_FLAG) != 0;
    (latency_us, codec, hdr)
}

pub(super) fn encode_handshake_caps(caps: u64) -> [u8; HANDSHAKE_CAPS_SIZE] {
    let mut out = [0u8; HANDSHAKE_CAPS_SIZE];
    out[0] = HANDSHAKE_CAPS_MAGIC;
    out[1..9].copy_from_slice(&caps.to_be_bytes());
    out
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayPreference {
    pub width: u16,
    pub height: u16,
    pub frames_per_second: u16,
}

impl DisplayPreference {
    pub fn new(width: u16, height: u16, frames_per_second: u16) -> Result<Self> {
        ensure!(
            Format::supports_dimensions(width.into(), height.into())
                && (1..=MAX_FPS).contains(&frames_per_second),
            "Unsupported display preference."
        );
        Ok(Self {
            width,
            height,
            frames_per_second,
        })
    }

    pub fn normalized(width: u32, height: u32, frames_per_second: u16) -> Result<Self> {
        ensure!(
            width >= 2 && height >= 2,
            "Display dimensions must be at least 2x2."
        );
        let limits = if width >= height {
            (MAX_LONG_EDGE, MAX_SHORT_EDGE)
        } else {
            (MAX_SHORT_EDGE, MAX_LONG_EDGE)
        };
        let scale = (f64::from(limits.0) / f64::from(width))
            .min(f64::from(limits.1) / f64::from(height))
            .min(1.0);
        let dimension = |pixels| ((f64::from(pixels) * scale).floor() as u16).max(2) & !1;
        Self::new(
            dimension(width),
            dimension(height),
            frames_per_second.clamp(1, MAX_FPS),
        )
    }

    pub(super) fn encode(preference: Option<Self>) -> Result<[u8; 6]> {
        let Some(preference) = preference else {
            return Ok([0; 6]);
        };
        let validated = Self::new(
            preference.width,
            preference.height,
            preference.frames_per_second,
        )?;
        let [w1, w2] = validated.width.to_be_bytes();
        let [h1, h2] = validated.height.to_be_bytes();
        let [f1, f2] = validated.frames_per_second.to_be_bytes();
        Ok([w1, w2, h1, h2, f1, f2])
    }

    pub(super) fn decode(bytes: [u8; 6]) -> Result<Option<Self>> {
        if bytes == [0; 6] {
            return Ok(None);
        }
        let [w1, w2, h1, h2, f1, f2] = bytes;
        Self::new(
            u16::from_be_bytes([w1, w2]),
            u16::from_be_bytes([h1, h2]),
            u16::from_be_bytes([f1, f2]),
        )
        .map(Some)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum CodecPreference {
    #[default]
    Auto = 0,
    H264 = 1,
    Hevc = 2,
    Av1 = 3,
}

impl CodecPreference {
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Auto),
            1 => Some(Self::H264),
            2 => Some(Self::Hevc),
            3 => Some(Self::Av1),
            _ => None,
        }
    }
}

impl TryFrom<u8> for CodecPreference {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        Self::from_byte(value).with_context(|| format!("Unknown codec preference: {value}."))
    }
}

impl From<CodecPreference> for u8 {
    fn from(preference: CodecPreference) -> Self {
        preference as u8
    }
}

/// Negotiates the stream codec using viewer/host capability masks with priority
/// `AV1 > HEVC > H.264`.
pub fn negotiate_codec(
    preference: CodecPreference,
    viewer_supported_mask: u8,
    host_supported_mask: u8,
) -> Codec {
    let viewer_mask = if viewer_supported_mask == 0 {
        CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1
    } else {
        viewer_supported_mask | CODEC_BIT_H264
    };
    let common = viewer_mask & (host_supported_mask | CODEC_BIT_H264);
    match preference {
        CodecPreference::Av1 if (common & CODEC_BIT_AV1) != 0 => return Codec::Av1,
        CodecPreference::Hevc if (common & CODEC_BIT_HEVC) != 0 => return Codec::Hevc,
        CodecPreference::H264 if (common & CODEC_BIT_H264) != 0 => return Codec::H264,
        _ => {}
    }
    if (common & CODEC_BIT_AV1) != 0 {
        Codec::Av1
    } else if (common & CODEC_BIT_HEVC) != 0 {
        Codec::Hevc
    } else {
        Codec::H264
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StreamPreference {
    pub display: Option<DisplayPreference>,
    pub codec: CodecPreference,
    pub max_fps: Option<u16>,
    pub target_bitrate_mbps: Option<u16>,
    pub supported_codecs: u8,
    pub hdr: bool,
    pub input_only: bool,
}

impl StreamPreference {
    pub fn new(
        display: Option<DisplayPreference>,
        codec: CodecPreference,
        max_fps: Option<u16>,
        target_bitrate_mbps: Option<u16>,
    ) -> Result<Self> {
        let preference = Self {
            display,
            codec,
            max_fps,
            target_bitrate_mbps,
            supported_codecs: 0,
            hdr: false,
            input_only: false,
        };
        preference.validate()?;
        Ok(preference)
    }

    pub const fn input_only() -> Self {
        Self {
            display: None,
            codec: CodecPreference::Auto,
            max_fps: None,
            target_bitrate_mbps: None,
            supported_codecs: 0,
            hdr: false,
            input_only: true,
        }
    }

    pub const fn with_supported_codecs(mut self, supported_codecs: u8) -> Self {
        self.supported_codecs = supported_codecs;
        self
    }

    pub const fn with_hdr(mut self, hdr: bool) -> Self {
        self.hdr = hdr;
        self
    }

    pub const fn with_input_only(mut self, input_only: bool) -> Self {
        self.input_only = input_only;
        self
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(display) = self.display {
            DisplayPreference::new(display.width, display.height, display.frames_per_second)?;
        }
        if let Some(max_fps) = self.max_fps {
            ensure!(
                (MIN_FPS_CAP..=MAX_FPS_CAP).contains(&max_fps),
                "Unsupported max FPS preference: {max_fps} (expected {MIN_FPS_CAP}..={MAX_FPS_CAP})."
            );
        }
        if let Some(mbps) = self.target_bitrate_mbps {
            validate_bitrate_mbps(mbps)?;
        }
        ensure!(
            self.supported_codecs & !ALL_CODEC_BITS == 0,
            "Unsupported codec capability mask: {:#x}.",
            self.supported_codecs
        );
        Ok(())
    }

    pub(super) fn encode(&self) -> Result<[u8; 13]> {
        self.validate()?;
        let display = DisplayPreference::encode(self.display)?;
        let [f1, f2] = self.max_fps.unwrap_or(0).to_be_bytes();
        let [b1, b2] = self.target_bitrate_mbps.unwrap_or(0).to_be_bytes();
        let mut out = [0u8; 13];
        out[..6].copy_from_slice(&display);
        out[6] = u8::from(self.codec);
        out[7] = f1;
        out[8] = f2;
        out[9] = b1;
        out[10] = b2;
        out[11] = self.supported_codecs;
        out[12] = (if self.hdr { STREAM_FLAG_HDR } else { 0 })
            | (if self.input_only {
                STREAM_FLAG_INPUT_ONLY
            } else {
                0
            });
        Ok(out)
    }

    pub(super) fn decode(bytes: [u8; 13]) -> Result<Self> {
        let display_bytes: [u8; 6] = bytes[..6].try_into()?;
        let display = DisplayPreference::decode(display_bytes)?;
        let codec = CodecPreference::try_from(bytes[6])?;
        let max_fps = match u16::from_be_bytes([bytes[7], bytes[8]]) {
            0 => None,
            fps => Some(fps),
        };
        let target_bitrate_mbps = match u16::from_be_bytes([bytes[9], bytes[10]]) {
            0 => None,
            mbps => Some(mbps),
        };
        ensure!(
            bytes[12] & !STREAM_FLAGS_ALL == 0,
            "Invalid stream preference flags: {:#x}.",
            bytes[12]
        );
        let preference = Self {
            display,
            codec,
            max_fps,
            target_bitrate_mbps,
            supported_codecs: bytes[11],
            hdr: (bytes[12] & STREAM_FLAG_HDR) != 0,
            input_only: (bytes[12] & STREAM_FLAG_INPUT_ONLY) != 0,
        };
        preference.validate()?;
        Ok(preference)
    }
}

fn validate_bitrate_mbps(mbps: u16) -> Result<()> {
    ensure!(
        (MIN_BITRATE_MBPS..=MAX_BITRATE_MBPS).contains(&mbps),
        "Bitrate {mbps} Mbps must be between {MIN_BITRATE_MBPS} and {MAX_BITRATE_MBPS} Mbps."
    );
    Ok(())
}

pub(super) fn encode_bitrate_mbps(mbps: Option<u16>) -> Result<u16> {
    match mbps {
        None => Ok(0),
        Some(value) => {
            validate_bitrate_mbps(value)?;
            Ok(value)
        }
    }
}

pub(super) fn decode_bitrate_mbps(raw: u16) -> Result<Option<u16>> {
    match raw {
        0 => Ok(None),
        value => {
            validate_bitrate_mbps(value)?;
            Ok(Some(value))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FecFeedbackReport {
    pub recovered_frames: u16,
    pub erased_frames: u16,
    pub recovered_shards: u16,
    pub total_data_shards: u16,
}

pub(super) fn encode_fec_feedback(report: FecFeedbackReport) -> [u8; 1 + FEC_FEEDBACK_SIZE] {
    let mut out = [0u8; 1 + FEC_FEEDBACK_SIZE];
    out[0] = FEC_FEEDBACK;
    out[1..3].copy_from_slice(&report.recovered_frames.to_be_bytes());
    out[3..5].copy_from_slice(&report.erased_frames.to_be_bytes());
    out[5..7].copy_from_slice(&report.recovered_shards.to_be_bytes());
    out[7..9].copy_from_slice(&report.total_data_shards.to_be_bytes());
    out
}

pub(super) fn decode_fec_feedback(bytes: &[u8]) -> Result<FecFeedbackReport> {
    ensure!(
        bytes.len() == FEC_FEEDBACK_SIZE,
        "Invalid FEC feedback payload length."
    );
    Ok(FecFeedbackReport {
        recovered_frames: u16::from_be_bytes([bytes[0], bytes[1]]),
        erased_frames: u16::from_be_bytes([bytes[2], bytes[3]]),
        recovered_shards: u16::from_be_bytes([bytes[4], bytes[5]]),
        total_data_shards: u16::from_be_bytes([bytes[6], bytes[7]]),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryRequest {
    Keyframe,
    InvalidateRefFrames {
        last_good_seq: u64,
        first_lost_seq: u64,
    },
}

pub(super) fn encode_delay_feedback(report: DelayFeedback) -> [u8; 1 + DELAY_FEEDBACK_SIZE] {
    let mut out = [0u8; 1 + DELAY_FEEDBACK_SIZE];
    out[0] = DELAY_FEEDBACK;
    out[1..5].copy_from_slice(&report.queuing_delay_us.to_be_bytes());
    out[5..9].copy_from_slice(&report.gradient_us_per_sec.to_be_bytes());
    out[9..13].copy_from_slice(&report.rx_bps.to_be_bytes());
    out[13] = u8::from(report.udp_active);
    out
}

pub(super) fn decode_delay_feedback(bytes: &[u8]) -> Result<DelayFeedback> {
    ensure!(
        bytes.len() == DELAY_FEEDBACK_SIZE,
        "Invalid delay feedback payload length."
    );
    ensure!(bytes[12] <= 1, "Invalid delay feedback udp_active flag.");
    Ok(DelayFeedback {
        queuing_delay_us: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        gradient_us_per_sec: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        rx_bps: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        udp_active: bytes[12] == 1,
    })
}

pub(super) fn encode_rfi_request(
    last_good_seq: u64,
    first_lost_seq: u64,
) -> [u8; 1 + RFI_REQUEST_SIZE] {
    let mut out = [0u8; 1 + RFI_REQUEST_SIZE];
    out[0] = RFI_REQUEST;
    out[1..9].copy_from_slice(&last_good_seq.to_be_bytes());
    out[9..17].copy_from_slice(&first_lost_seq.to_be_bytes());
    out
}

pub(super) fn decode_rfi_request(bytes: &[u8]) -> Result<(u64, u64)> {
    ensure!(
        bytes.len() == RFI_REQUEST_SIZE,
        "Invalid RFI request payload length."
    );
    let last_good_seq = u64::from_be_bytes(bytes[0..8].try_into()?);
    let first_lost_seq = u64::from_be_bytes(bytes[8..16].try_into()?);
    Ok((last_good_seq, first_lost_seq))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn format_packet(format: Format, can_control: bool) -> [u8; 9] {
    format_packet_with_mode(format, can_control, false)
}

pub(super) fn format_packet_with_mode(
    format: Format,
    can_control: bool,
    input_only: bool,
) -> [u8; 9] {
    let [w1, w2] = format.width.to_be_bytes();
    let [h1, h2] = format.height.to_be_bytes();
    let [f1, f2] = format.frames_per_second.to_be_bytes();
    let flags = (if format.hdr { STREAM_FLAG_HDR } else { 0 })
        | (if input_only {
            STREAM_FLAG_INPUT_ONLY
        } else {
            0
        });
    [
        format.codec as u8,
        u8::from(can_control),
        w1,
        w2,
        h1,
        h2,
        f1,
        f2,
        flags,
    ]
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parse_format(bytes: [u8; 9]) -> Result<(Format, bool)> {
    let (format, can_control, _) = parse_format_with_mode(bytes)?;
    Ok((format, can_control))
}

pub(super) fn parse_format_with_mode(bytes: [u8; 9]) -> Result<(Format, bool, bool)> {
    let [codec, control, w1, w2, h1, h2, f1, f2, flags] = bytes;
    let codec = match codec {
        1 => Codec::H264,
        2 => Codec::Hevc,
        3 => Codec::Av1,
        _ => bail!("Unsupported video codec."),
    };
    ensure!(
        control <= 1 && (flags & !STREAM_FLAGS_ALL) == 0,
        "Invalid session options."
    );
    let format = Format {
        codec,
        width: u16::from_be_bytes([w1, w2]),
        height: u16::from_be_bytes([h1, h2]),
        frames_per_second: u16::from_be_bytes([f1, f2]),
        hdr: (flags & STREAM_FLAG_HDR) != 0,
    };
    format.validate()?;
    Ok((format, control == 1, (flags & STREAM_FLAG_INPUT_ONLY) != 0))
}
