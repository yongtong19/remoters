//! Linux desktop capture, hardware/software encoding, and video decoding.

#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod decoder;
#[cfg(target_os = "linux")]
mod encoder;
#[cfg(any(target_os = "linux", test))]
mod ffmpeg_args;
#[cfg(any(target_os = "linux", test))]
mod ivf;
#[cfg(any(target_os = "linux", test))]
mod nvenc;
#[cfg(any(target_os = "linux", test))]
mod nvenc_ffi;
#[cfg(any(target_os = "linux", test))]
mod pipewire;

#[cfg(target_os = "linux")]
pub use crate::platform::linux::CursorDetector;
#[cfg(target_os = "linux")]
pub use decoder::Decoder;
#[cfg(target_os = "linux")]
pub use encoder::Encoder;
#[cfg(target_os = "linux")]
pub use ffmpeg_args::{
    probe_av1_decoder, probe_av1_encoder, probe_hdr_encoder, probe_hevc_decoder, probe_hevc_encoder,
};
