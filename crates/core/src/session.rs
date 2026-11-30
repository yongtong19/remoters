//! Direct session transports. The desktop applications use QUIC.
mod congestion;
pub(crate) mod delay_cc;
mod fec;
pub(crate) mod input_queue;
mod quic;
pub(crate) mod udp_video;
pub mod webrtc;

pub use crate::coherence::{
    CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
    CoherenceWindowRect, CoherenceWindowState, MAX_COHERENCE_APPS, MAX_COHERENCE_MSG_BYTES,
    MAX_COHERENCE_WINDOWS,
};
pub use crate::kvm::{
    KvmControlMessage, KvmPeerEdgeConfig, KvmTopology, MAX_KVM_MSG_BYTES, ScreenEdge,
    SidecarDisplaySpec,
};
pub use crate::protocol::{Control, HostDisplayDescriptor};
pub use crate::ui_tree::{
    UiNode, UiRect, UiTreeHandler, UiTreeRequest, UiTreeScope, UiTreeSnapshot,
};
pub use delay_cc::DelayFeedback;
pub use quic::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AgentQuicRecv, AgentQuicSend, AgentStreamFuture,
    AgentStreamHandler, AudioFrame, AuxSender, CAP_AUX_AGENT, CAP_AUX_LZ4, CODEC_BIT_AV1,
    CODEC_BIT_H264, CODEC_BIT_HEVC, ClipboardData, ClipboardImageFormat, CodecPreference,
    CursorImage, CursorShape, CursorUpdate, DisplayPreference, FileTransferMetadata,
    FileTransferPurpose, HostInput, HostInputReceiver, HostSession, HostVideoSender,
    IrohConnectConfig, IrohHostConfig, KeyframeRequestBreakdown, MAX_AUDIO_SAMPLES,
    MAX_CLIPBOARD_FILES_COUNT, MAX_CLIPBOARD_FILES_TOTAL_BYTES, MAX_CLIPBOARD_IMAGE_BYTES,
    MAX_CLIPBOARD_TEXT_BYTES, MAX_CURSOR_DIMENSION, MAX_DROP_FILES_COUNT, MAX_FILE_TRANSFER_BYTES,
    MAX_MIC_SAMPLES, MIC_CHANNELS, MIC_FRAME_HEADER_BYTES, MIC_SAMPLE_RATE, MicFrame,
    MicFrameReceiver, MicJitterQueue, PendingHostSession, ReceivedFile, ReceivedFileBatch,
    RecoveryRequest, SessionAuxiliary, SessionHost, StaticFrameBatch, StaticFramePatch,
    StreamPreference, TransportPath, TransportStats, ViewerConnectOptions, ViewerSession,
    default_file_staging_dir, negotiate_codec, next_file_batch_id, sanitize_relative_path,
    unique_destination,
};
