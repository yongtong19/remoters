//! Pure-Rust native Windows 11 desktop shell for Remote.rs.
//!
//! Architecture:
//! - Single native Rust binary using `windows = "0.61"` (`windows-rs`) — zero C++/CMake,
//!   zero `.NET SDK`, zero WinAppSDK runtime bloat, zero FFI boundary overhead on Windows.
//! - DirectComposition visual tree on a `WS_EX_NOREDIRECTIONBITMAP` `HWND`:
//!   opaque `DXGI_SWAP_EFFECT_FLIP_DISCARD` 3-buffer video visual strictly behind a
//!   premultiplied-alpha Direct2D 1.3 + DirectWrite 3 UI/HUD visual.
//! - Dedicated `THREAD_PRIORITY_HIGHEST` video present thread woken directly via OS Event
//!   from `desktop-engine`'s `video_wake` signal (zero heap allocations, zero frame drops
//!   during Win32 `WM_ENTERSIZEMOVE` modal drag/resize loops, zero UI redraws on mouse move).
//! - Native borderless Coherence `HWND` projection (`WS_POPUP | WS_THICKFRAME`,
//!   `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`, `WM_NCHITTEST` drag/resize).

pub mod app_state;
pub mod cli;
pub mod engine_bridge;
pub mod i18n;
pub mod theme;
pub mod video_math;

#[cfg(target_os = "windows")]
pub mod coherence_window;
#[cfg(target_os = "windows")]
pub mod d2d_renderer;
#[cfg(target_os = "windows")]
pub mod main_window;
#[cfg(target_os = "windows")]
pub mod tray_icon;
#[cfg(target_os = "windows")]
pub mod video_layer;
