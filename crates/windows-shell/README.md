# Remote.rs Native Windows Shell (`crates/windows-shell/`)

**100% Pure-Rust** native Windows 11 desktop client built on `windows = "0.61"` (`windows-rs`) using **Win32 + DirectComposition + Direct2D 1.3 / DirectWrite 3 + DWM** — zero C++/CMake, zero `.NET SDK`, zero WinAppSDK runtime bloat, and zero FFI boundary overhead when wired directly into `crates/desktop-engine`.

## Architecture Highlights
- **Single Pure-Rust Binary**: Pure-Rust Win32 `.res` embedding (`build.rs`) for `packaging/icons/remoters.ico` + Per-Monitor V2 DPI manifest (`RT_MANIFEST` ID 1) with zero external tools.
- **Zero-Copy DirectComposition Layering**: Single `WS_EX_NOREDIRECTIONBITMAP` `HWND` with opaque `DXGI_SWAP_EFFECT_FLIP_DISCARD` 3-buffer video visual strictly behind a premultiplied-alpha Direct2D 1.3 UI/HUD visual; all `IDCompositionDevice::Commit()` calls serialized via a shared `Arc<Mutex<()>>`.
- **Zero-Drop 120/144/360 Hz Drag Invariant (#495 & #500)**:
  - Dedicated `THREAD_PRIORITY_HIGHEST` `VideoPresentThread` (`video_layer.rs`) sleeps on a Win32 OS Event (`0%` idle CPU) and wakes directly from `EngineBridge`'s `video_wake` callback, presenting frames independently of Win32's modal `WM_ENTERSIZEMOVE` drag loop.
  - Mouse moves over the live video surface trigger **0** Direct2D UI redraws.
  - Pointer coordinates map strictly through the active `aspect_fit_rect` (`map_session_px_to_host_normalized`) so letterboxed/pillarboxed sessions stay pixel-accurate.
- **Native Borderless Coherence `HWND` Projection (`coherence_window.rs`)**: Independent `WS_POPUP | WS_THICKFRAME` windows with Windows 11 rounded corners (`DWMWCP_ROUND`), native `WM_NCHITTEST` drag/resize, fast `CopySubresourceRegion` for matching `BGRA8`, and `ID3D11VideoContext::VideoProcessorBlt` crop fallback for `NV12`/`P010`/`R10G10B10A2` YUV/HDR frames.
- **Strict Teardown Order (#505)**: (1) silence engine callbacks, (2) stop & join `VideoPresentThread`, (3) close Coherence windows, (4) release DComp/D2D/D3D11 resources.
- **Full Light & Dark Mode + `en` / `zh-CN` Localization + `--ui-fixture` Mode**.

## Build & Test on Windows
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-windows-native.ps1 -Config Release -RunTests
```
