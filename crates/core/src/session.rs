//! Direct session transports. The desktop applications use QUIC.
mod congestion;
pub(crate) mod delay_cc;
mod fec;
mod quic;
pub(crate) mod udp_video;
pub mod webrtc;

pub use crate::protocol::{Control, HostDisplayDescriptor};
pub use delay_cc::DelayFeedback;
pub use quic::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AudioFrame, AuxSender, CODEC_BIT_AV1, CODEC_BIT_H264,
    CODEC_BIT_HEVC, ClipboardData, ClipboardImageFormat, CodecPreference, CursorImage, CursorShape,
    CursorUpdate, DisplayPreference, HostInput, HostInputReceiver, HostSession, HostVideoSender,
    IrohConnectConfig, IrohHostConfig, KeyframeRequestBreakdown, MAX_AUDIO_SAMPLES,
    MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES, MAX_CURSOR_DIMENSION,
    MAX_FILE_TRANSFER_BYTES, MAX_MIC_SAMPLES, MIC_CHANNELS, MIC_FRAME_HEADER_BYTES,
    MIC_SAMPLE_RATE, MicFrame, MicFrameReceiver, MicJitterQueue, PendingHostSession, ReceivedFile,
    RecoveryRequest, SessionAuxiliary, SessionHost, StreamPreference, TransportPath,
    TransportStats, ViewerSession, negotiate_codec, sanitize_relative_path, unique_destination,
};
