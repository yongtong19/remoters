pub mod display;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod linux_video_layer;
#[cfg(any(target_os = "macos", test))]
pub mod macos_video_layer;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub mod windows_video_layer;

#[cfg(target_os = "macos")]
pub use remoters_desktop_engine::platform::install_drag_handlers;
pub use remoters_desktop_engine::platform::{VideoFrame, file_drop, request_host_permissions};
#[cfg(target_os = "linux")]
pub use remoters_desktop_engine::platform::{linux, wayland_portal};
