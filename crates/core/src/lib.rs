pub mod account;
pub mod coherence;
pub mod kvm;
pub mod network;
pub mod protocol;
pub mod replay;
pub mod session;
pub mod static_frame;
pub mod ui_tree;
pub mod update;
pub mod video;
mod webrtc;

pub use coherence::{
    CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
    CoherenceWindowRect, CoherenceWindowState, MAX_COHERENCE_APPS, MAX_COHERENCE_MSG_BYTES,
    MAX_COHERENCE_WINDOWS,
};
pub use kvm::{
    KvmControlMessage, KvmPeerEdgeConfig, KvmTopology, MAX_KVM_MSG_BYTES, ScreenEdge,
    SidecarDisplaySpec,
};
pub use protocol::{Button, Control, GamepadState, HostDisplayDescriptor, Input, Point};
pub use session::{
    AgentQuicRecv, AgentQuicSend, AgentStreamFuture, AgentStreamHandler, CAP_AUX_AGENT,
    CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC,
};
pub use ui_tree::{UiNode, UiRect, UiTreeHandler, UiTreeRequest, UiTreeScope, UiTreeSnapshot};

pub const DEFAULT_PORT: u16 = 47821;
