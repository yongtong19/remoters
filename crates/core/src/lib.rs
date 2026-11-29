pub mod account;
pub mod network;
pub mod protocol;
pub mod session;
pub mod static_frame;
pub mod update;
pub mod video;
mod webrtc;

pub use protocol::{Button, Control, GamepadState, HostDisplayDescriptor, Input, Point};
pub use session::{CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC};

pub const DEFAULT_PORT: u16 = 47821;
