#[cfg(windows)]
#[path = "quic_windows.rs"]
mod windows_runtime;

#[cfg(windows)]
pub(super) use windows_runtime::{BlockingPacerTimer, TimerWaitOutcome, WindowsShutdownEvent};

mod aux_stream;
mod aux_types;
mod conn;
mod host;
mod protocol;
mod transport;
mod viewer;

#[cfg(test)]
mod tests;

pub use crate::network::nat_relay::{IrohConnectConfig, IrohHostConfig, TransportPath};
pub use crate::static_frame::{StaticFrameBatch, StaticFramePatch};
pub use aux_stream::{
    AgentQuicRecv, AgentQuicSend, AgentStreamFuture, AgentStreamHandler, AuxSender,
};
pub use aux_types::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AudioFrame, ClipboardData, ClipboardImageFormat,
    CursorImage, CursorShape, CursorUpdate, FileTransferMetadata, FileTransferPurpose,
    MAX_AUDIO_SAMPLES, MAX_CLIPBOARD_FILES_COUNT, MAX_CLIPBOARD_FILES_TOTAL_BYTES,
    MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES, MAX_CURSOR_DIMENSION,
    MAX_DROP_FILES_COUNT, MAX_FILE_TRANSFER_BYTES, MAX_MIC_SAMPLES, MIC_CHANNELS,
    MIC_FRAME_HEADER_BYTES, MIC_SAMPLE_RATE, MicFrame, MicFrameReceiver, MicJitterQueue,
    ReceivedFile, ReceivedFileBatch, SessionAuxiliary, default_file_staging_dir,
    next_file_batch_id, sanitize_relative_path, unique_destination,
};
pub use host::{
    HostInput, HostInputReceiver, HostSession, HostVideoSender, PendingHostSession, SessionHost,
};
pub use protocol::{
    CAP_AUX_AGENT, CAP_AUX_LZ4, CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC, CodecPreference,
    DisplayPreference, RecoveryRequest, StreamPreference, negotiate_codec,
};
pub use transport::TransportStats;
pub use viewer::{KeyframeRequestBreakdown, ViewerConnectOptions, ViewerSession};
