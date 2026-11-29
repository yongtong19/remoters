# Remote.rs Native Desktop Architecture (Shared Rust Engine + Native macOS / Windows Shells)

This document defines the architecture, module separation, zero-copy media pipeline, threading/ownership contract, and incremental migration plan for moving Remote.rs desktop clients from GPUI (`crates/desktop`) to native platform UI shells (`apps/macos` in SwiftUI/AppKit over `crates/desktop-ffi`, and `crates/windows-shell` in 100% pure Rust `windows-rs` Win32 + DirectComposition + Direct2D 1.3 calling `crates/desktop-engine` directly with zero FFI hop) backed by a shared Rust desktop engine (`crates/desktop-engine` + `crates/desktop-ffi`).

> **Migration invariant**: `crates/desktop` (the existing GPUI client) remains intact, building, and passing tests throughout the migration. New native shells link against `crates/desktop-engine` / `crates/desktop-ffi` without disturbing GPUI.

---

## 1. Crate & Workspace Architecture

```
crates/
  core/              # Existing QUIC/iroh/WebRTC transport, protocol, account HTTP/WS, replay muxer, coherence/KVM types
  desktop-engine/    # Shared, 100% GPUI-free Rust desktop engine (rlib) — consumed directly by crates/windows-shell and crates/desktop-ffi
  desktop-ffi/       # Stable C11 ABI bridge (staticlib + cdylib + rlib) + include/remoters_desktop.h — consumed by apps/macos (SwiftPM)
  windows-shell/     # Native Windows shell (100% pure Rust windows-rs: Win32 + DirectComposition + Direct2D 1.3 + native HWND Coherence, zero FFI hop)
  desktop/           # Existing GPUI desktop binary (unchanged during migration)
  android-ffi/       # Existing Android JNI bridge (reference FFI pattern)
  server/            # Existing Control Tower server

apps/
  macos/             # Native macOS shell (SwiftPM + SwiftUI/AppKit + AVSampleBufferDisplayLayer + native NSWindow Coherence)
```

### Audit of `crates/desktop/src/` — GPUI-Coupled vs. Reusable Engine Modules

| Category | `crates/desktop/src/` Modules | GPUI Coupling Found in Audit | Target Disposition |
| :--- | :--- | :--- | :--- |
| **Pure UI (Replace with Native Shells)** | `ui/*`, `account_ui/*`, `app/state.rs`, `app/input.rs`, `app/session_lifecycle.rs`, `main.rs`, `tray.rs`, `tray/*` | Heavy GPUI (`Entity`, `Context`, `Window`, `Div`, `gpui_component`) | Replaced by `apps/macos` (SwiftUI/AppKit) and `apps/windows` (Win32/Direct2D). `crates/desktop` stays intact during transition. |
| **Zero-GPUI Engine Modules (Direct Reuse)** | `account.rs`, `audio.rs`, `debug.rs`, `gamepad.rs`, `headless.rs`, `host_service.rs`, `i18n.rs`, `i18n/*`, `linux_service.rs`, `macos_service.rs`, `metrics.rs`, `privacy.rs`, `sharing.rs`, `sidecar.rs`, `soft_kvm.rs`, `webrtc_http.rs`, `windows_service.rs`, `codec/apple/*`, `codec/macos.rs`, `platform/coherence/*`, `platform/file_drop.rs`, `platform/macos_cg_input.rs`, `platform/macos_mouse.rs`, `platform/macos_power.rs`, `platform/ui_tree/*`, `app/updater.rs`, `account_ui/helpers.rs` | **0 lines of GPUI** | Owned by `crates/desktop-engine` (direct port/shared core). |
| **Thinly-Coupled Engine Modules (Trivial Decoupling)** | `codec/windows/*` (11 files), `platform.rs` (`VideoFrame`), `mcp/vision.rs` | Only imports `gpui::{ID3D11Device, ID3D11Texture2D}` (which are direct re-exports of `windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D}`). | Replace `gpui::ID3D11*` with `windows::Win32::Graphics::Direct3D11::ID3D11*` directly in `desktop-engine`. |
| **Surface/Adapter Decoupling Required** | `viewer.rs` (5 lines), `replay_dvr.rs` (1 line), `static_overlay.rs` (8 lines), `coherence.rs` (3 lines), `clipboard.rs` (7 lines), `platform/display.rs` (3 lines), `preview.rs` (11 lines) | - `viewer.rs` / `replay_dvr.rs` take `&gpui::Window` solely to extract `d3d11_device()` on Windows.<br>- `static_overlay.rs` wraps raw BGRA8 `Vec<u8>` in `Arc<gpui::RenderImage>`.<br>- `coherence.rs` stores `gpui::WindowHandle` + `gpui::Modifiers`.<br>- `clipboard.rs` falls back to `gpui::App` clipboard.<br>- `platform/display.rs` implements `gpui_component::SelectItem`. | - Pass `Option<ID3D11Device>` explicitly via `EngineGpuContext`.<br>- Expose GPUI-free `StaticOverlayFrame` (`Arc<Vec<u8>>` BGRA8 + dirty rects).<br>- Emit Coherence window snapshots to native shells (`NSWindow` / `HWND`).<br>- Native shells handle OS clipboard read/write and send payloads over FFI.<br>- Return plain `DisplayDescriptor` structs (JSON over FFI). |
| **GPUI Compositor Workarounds (Eliminated)** | `platform/macos_video_layer.rs`, `platform/windows_video_layer.rs`, `platform/linux_video_layer.rs` | Inserted native `AVSampleBufferDisplayLayer` / DirectComposition visual behind GPUI's `GPUIView` / `topmost=true` target. | Native shells host `AVSampleBufferDisplayLayer` (macOS) and `IDCompositionTarget` + Flip-Discard swapchain (Windows) **directly** as first-class views/visuals. |

---

## 2. C-ABI Contract (`crates/desktop-ffi/include/remoters_desktop.h`)

The contract uses a **hybrid C-ABI + JSON-DTO design** (inspired by `crates/android-ffi`, extended with zero-copy native GPU frame structs for desktop):

- **Hot-path media & input** use zero-allocation `#[repr(C)]` structs and scalar calls:
  - `remoters_session_acquire_video_frame` -> `RemotersVideoFrame`
  - `remoters_session_acquire_rewind_frame` -> `RemotersVideoFrame`
  - `remoters_session_acquire_static_overlay` -> `RemotersStaticOverlayFrame`
  - `remoters_session_send_pointer_move / button / scroll / key / text_input / gamepad / release_all`
- **Structured state & commands** (accounts, devices, groups, WoL, host/service snapshots, session telemetry, Coherence window snapshots, Soft KVM topology, Sidecar specs, settings) use UTF-8 JSON DTOs to keep the C ABI compact, forward-compatible, and trivial to bind in both Swift (`Codable`) and C++20.
- **Panic safety**: Every `extern "C"` entrypoint wraps its body in `std::panic::catch_unwind`, records a thread-local error message retrievable via `remoters_last_error_message()`, and returns `REMOTERS_ERR_PANIC` rather than unwinding across FFI.

---

## 3. Zero-Copy Video, Color Accuracy, Static-RGB & Rewind Pipeline

### 3.1 macOS Zero-Copy Delivery (`CVPixelBufferRef` -> `AVSampleBufferDisplayLayer`)

1. VideoToolbox hardware decoder (`VTDecompressionSession`) outputs an IOSurface-backed `CVPixelBuffer` (`420f`/`420v` for 8-bit SDR; `x420` 10-bit P010 for HDR10).
2. Decoder stores `Arc<VideoSurface>` in the session's lock-protected single-slot mailbox, increments `frame_seq`, and triggers the dedicated `video_wake_callback(session_id, frame_source, video_wake_user_data)` **without** touching the `EventQueue` mutex or allocating JSON/heap memory (zero coupling to UI draining; macOS dispatches onto a non-starved GCD serial queue / `.common` RunLoop mode outside `NSEventTrackingRunLoopMode` so 120Hz video never drops during window drag/resize).
3. The presentation path calls `remoters_session_acquire_video_frame(engine, session_id, last_seen_seq, &frame, &has_new)`.
4. If `has_new == true`:
   - `frame.surface_kind == REMOTERS_SURFACE_MACOS_CV_PIXEL_BUFFER`
   - `_rust_owner` holds the `+1` CoreFoundation retain (`CFRetain` on acquire, `CFRelease` on `remoters_video_frame_release`). `frame.native_surface` (`CVPixelBufferRef`) and `frame.native_aux_handle` (`IOSurfaceRef`) are **borrowed** pointers valid until `remoters_video_frame_release(&frame)` — Swift MUST use `Unmanaged.fromOpaque(...).takeUnretainedValue()` and MUST NOT call `CFRelease` directly.
   - **Color accuracy**:
     - When `frame.is_sdr_8bit == true` (`420f` / `420v`), the shell tags `CVImageBufferColorPrimaries = ITU_R_709_2`, `CVImageBufferTransferFunction = sRGB`, `CVImageBufferYCbCrMatrix = ITU_R_709_2` (1-13-1) before building `CMVideoFormatDescription` + `CMSampleBuffer` so macOS SDR desktop colors match sRGB with zero BT.709 gamma shift.
     - When `frame.is_hdr == true` (`frame.color_space == REMOTERS_COLOR_SPACE_HDR10_BT2020_PQ`), PQ ST.2084 / BT.2020 attachments are preserved untouched so `AVSampleBufferDisplayLayer` engages Mini-LED XDR EDR headroom natively.
   - **Coherence projection**: Swift retains/reuses the exact same `CVPixelBufferRef` across the main session view and all borderless `NSWindow` Coherence crop layers (zero extra copies).
   - Swift calls `remoters_video_frame_release(&frame)` immediately after enqueuing the `CMSampleBuffer` (CoreMedia retains the underlying `CVPixelBuffer` internally).

### 3.2 Windows Zero-Copy Delivery (`ID3D11Texture2D` -> DirectComposition Flip-Discard)

1. The Windows shell creates its hardware `ID3D11Device` with `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT` and `ID3D10Multithread::SetMultithreadProtected(TRUE)`, and passes it via `RemotersEngineConfig.d3d11_device` (or `remoters_engine_set_d3d11_device`). Rust calls `AddRef()` and stores it for all session MFT/HW decoders and rewind decoders. On `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET`, the shell calls `remoters_engine_set_d3d11_device(engine, NULL)` to drop stale device refs before recreating and rebinding its new `ID3D11Device`.
2. Media Foundation hardware decoder + D3D11 VideoProcessor outputs `ID3D11Texture2D` (`DXGI_FORMAT_B8G8R8A8_UNORM` or `DXGI_FORMAT_P010`) on **that exact same device**, updates the lock-isolated mailbox, and fires `video_wake_callback(session_id, frame_source, ctx)` (dispatched to a dedicated DirectFlip present thread or `WM_APP_VIDEO_WAKE` even inside modal `WM_ENTERSIZEMOVE` drag loops).
3. The presenter calls `remoters_session_acquire_video_frame(...)`:
   - `frame.surface_kind == REMOTERS_SURFACE_WINDOWS_D3D11_TEXTURE2D`
   - `_rust_owner` holds the `+1` COM `AddRef` (and optional owned DXGI NT `HANDLE`). `frame.native_surface` (`ID3D11Texture2D*`) and `frame.native_aux_handle` are **borrowed** pointers valid until `remoters_video_frame_release(&frame)` — C++ MUST NOT call `Release()` / `CloseHandle()` directly on them (call `AddRef()` only if keeping a texture past `remoters_video_frame_release`).
   - If the decoder ever operates on an auxiliary D3D11 device, Rust exports a `D3D11_RESOURCE_MISC_SHARED_NTHANDLE` DXGI NT `HANDLE` in `frame.native_aux_handle` (`REMOTERS_SURFACE_WINDOWS_DXGI_SHARED_HANDLE`) so the shell can open it with `ID3D11Device1::OpenSharedResource1` without CPU readback.
   - The shell blits via `CopyResource` / `CopySubresourceRegion` / `ID3D11VideoContext::VideoProcessorBlt` into its opaque `DXGI_SWAP_EFFECT_FLIP_DISCARD` (`DXGI_ALPHA_MODE_IGNORE`) DirectComposition visual layered strictly behind the premultiplied-alpha Direct2D 1.3 HUD visual, and calls `remoters_video_frame_release(&frame)` immediately after `Present(0, 0)`.

### 3.3 Static-RGB Lossless Overlay & Instant Replay Rewind

- **Static-RGB**: When the remote screen settles, QOI RGB patches decode into a lazily allocated `Arc<StaticOverlayData>` BGRA8 buffer + `Vec<RemotersStaticPatchRect>`. Calling `remoters_session_acquire_static_overlay` returns a borrowed pointer kept alive by `_rust_owner` until `remoters_static_overlay_release`. As soon as motion resumes or resolution changes, the engine drops the `Arc` (0 bytes resident) and emits `REMOTERS_EVENT_SESSION_STATIC_OVERLAY` with `{"active": false}`.
- **Instant Replay & Rewind**: When `preset_secs == 0` (`Off`, default), `ReplayRingBuffer` is `None` (0 bytes, single atomic load on hot path). When active, `remoters_session_rewind_enter` spawns a bounded rewind decode worker that outputs frames through `remoters_session_acquire_rewind_frame` using the exact same zero-copy `RemotersVideoFrame` struct (`frame_source == REMOTERS_FRAME_SOURCE_REWIND`). Exiting rewind stops and joins the worker thread immediately.

---

## 4. Threading Model, Wakeup Coalescing & Zero-Idle-Overhead Guarantees

```
[Tokio Runtime (2-4 workers)]   [HW Decode Thread(s)]   [Account / IPC Threads]
            \                           |                         /
             +------> [EventQueue (Mutex<VecDeque>) + WakeGate] <-+
                                        |
                          atomic flag (coalesced 1->0)
                                        |
                                 wake_callback(ctx)
                                        |
         +------------------------------+------------------------------+
         | macOS: dispatch_async(main)  | Windows: PostMessageW(hwnd)  |
         +------------------------------+------------------------------+
                                        |
             UI Main Thread drains `remoters_engine_poll_event()` loop
             + calls `remoters_session_acquire_video_frame()` if needed
```

- **Coalesced wakeups & lock-isolated 120/144/360Hz video wake**:
  - UI/state events use an `AtomicBool` (`wake_pending`) on `EventBus` so at most one `wake_callback` is in flight until the UI main thread drains `remoters_engine_poll_event()`.
  - Decoded live/rewind video frames write to a **single-slot latest-frame `VideoMailbox`** (drain-to-latest — zero sticky +1 frame queue latency) and invoke `video_wake_callback(session_id, frame_source, user_data)` directly without acquiring the `EventBus` queue mutex or allocating JSON/heap memory. macOS enqueues directly to `AVSampleBufferDisplayLayer` on a non-starved GCD queue / `.common` RunLoop mode outside `NSEventTrackingRunLoopMode`; Windows presents onto DirectComposition Flip-Discard on a dedicated presenter thread / `WM_APP_VIDEO_WAKE` even during modal `WM_ENTERSIZEMOVE` drags.
  - Phase 2 engine extraction will also incorporate host-side `Input::Move` coalescing + dedicated input-injection thread (avoiding `SendInput` priority inversion against video fanout), event-driven desktop gap handling in `Balanced` pacing (no 36ms re-priming freeze on 90fps mouse drags), and LAN-aware UDP pacing with Windows high-resolution waitable timers.
- **Zero idle overhead**:
  - No polling timers are required in Swift or Win32.
  - Replay DVR, Coherence, Static-RGB, Soft KVM, Sidecar, and Host Sharing all allocate **zero threads, zero timers, and zero buffers** until explicitly enabled.
- **Safe shutdown**: `remoters_engine_shutdown(engine)` atomically disables `wake_callback`, acquires the callback lock to ensure no in-flight callback is running, closes all viewer sessions, stops in-process hosting and background workers, and shuts down the Tokio runtime cleanly before returning. Calling `remoters_engine_destroy(engine)` afterwards frees all memory with 0 leaked threads or handles.

---

## 5. Background Daemon & Service Compatibility

Native shells MUST call `remoters_run_cli_mode(argc, argv, &handled, &exit_code)` at the very start of `main()` / `wWinMain()` **before** initializing AppKit (`NSApplication`) or Win32 GUI windows:

- **macOS**: `--macos-daemon`, `--macos-agent`, `--macos-install-service`, `--macos-uninstall-service`, `--virtual-display-worker`, `--headless`, `--mcp-stdio`, `--version`, `--help`.
  - IPC socket: `/var/run/remoters-host-ipc.sock` (or `REMOTERS_IPC_ENDPOINT` / `/tmp/remoters-service-<uid>.sock`).
- **Windows**: `--windows-service`, `--windows-service-worker`, `--windows-install-service`, `--windows-uninstall-service`, `--headless`, `--mcp-stdio`, `--version`, `--help`.
  - IPC named pipe: `\\.\pipe\remoters-service` (or `REMOTERS_IPC_ENDPOINT`).
- Wire protocol: Existing JSON-lines `ServiceRequestEnvelope` / `ServiceResponse` (`PROTOCOL_VERSION = 1`) with `HostServiceSnapshot` and `PendingApprovalRequest`, ensuring 100% compatibility with already-installed LaunchDaemons and `RemotersService` SCM services.

---

## 6. JSON Payload Schemas (Summary)

All JSON payloads use snake_case field names matching `remoters-core`:

- **`remoters_parse_cli_args`**:
  `{ "action": "none"|"version"|"help"|"macos_daemon"|..., "ui_fixture": "home"|null, "theme_override": "system"|"light"|"dark"|null, "config_dir": string|null, "account_server": string|null, "connect": "ip:port"|null, "code": string|null, "share": bool, "view_only": bool, "privacy_screen": bool }`
- **`remoters_settings_get_json` / `update_json`**:
  `{ "config_dir": string, "locale": "en"|"zh-CN"|"es"|"fr"|"ja"|"ko", "theme": "system"|"light"|"dark", "frame_pacing": "low_latency"|"balanced", "codec_preference": "auto"|"av1"|"hevc"|"h264", "hdr_enabled": bool, "bitrate_mbps": number|null, "fps_cap": number|null, "static_rgb_enabled": bool, "replay_preset_secs": 0|30|60|120|300 }`
- **`remoters_session_open` (`connect_params_json`)**:
  `{ "address": "198.51.100.10:47821", "pairing_code": "123456", "title": "Studio Mac", "codec_preference": "auto", "hdr": false, "resolution": { "mode": "match_window"|"native"|"custom", "width": 1920, "height": 1080 }, "fps_cap": 60, "bitrate_mbps": null, "frame_pacing": "low_latency", "relay_fallback": { "server_url": "...", "token": "...", "device_id": "...", "iroh_endpoint_id": "...", "iroh_relay_url": "...", "iroh_direct_addrs": [] } | null, "remote_control_device_id": string|null }`
- **`REMOTERS_EVENT_SESSION_STATE_CHANGED`**:
  `{ "status": "connecting"|"reconnecting"|"live"|"closed", "can_control": bool, "host_os": "unknown"|"macos"|"windows"|"linux", "audio_muted": bool, "mic_enabled": bool, "remote_privacy": bool, "static_rgb_enabled": bool, "replay_preset_secs": number, "coherence_enabled": bool, "error": string|null }`
- **`remoters_session_coherence_get_snapshot_json`**:
  `{ "enabled": bool, "generation": u64, "screen_width": u32, "screen_height": u32, "host_os": "macos"|"windows"|"linux"|"unknown", "windows": [{ "window_id": u64, "owner_id": u64|null, "pid": u32, "title": string, "app_name": string, "bounds": { "x": i32, "y": i32, "width": u32, "height": u32 }, "state": "normal"|"minimized"|"maximized"|"fullscreen", "z_order": u32, "focused": bool }], "apps": [{ "id": string, "name": string, "path": string }] }`
- **`remoters_host_get_state_json` / `remoters_service_get_snapshot_json`**:
  Matches `HostServiceSnapshot` fields (`protocol_version`, `running`, `sharing`, `pairing_code`, `bind_addr`, `lan_addresses`, `display_target`, `control_mode`, `view_only`, `privacy_screen`, `viewer_count`, `peers`, `active_format`, `pending_approvals`, `service_status`, `ipc_endpoint`, `last_error`).

---

## 7. Security Boundaries

1. **No secret logging**: Passwords, auth tokens, TOTP codes, and pairing codes are never printed to stdout/stderr or debug logs.
2. **Path traversal defense**: All incoming/outgoing file transfer relative paths are validated through `remoters_core::session::sanitize_relative_path` before touching the filesystem.
3. **Command allowlisting**: Remote Control Tower commands (`start_share`, `stop_share`, `rotate_code`, `set_privacy_screen`, `set_control_mode`, `disconnect_peer`) and Coherence app launches validate against strict typed enums and host app allowlists.
4. **Build hygiene**: `web/dist/` remains untracked in git (never committed).

---

## 8. Phased Rollout Plan

1. **Phase 1 (Current Milestone)**:
   - Publish `docs/native-desktop-architecture.md` and `crates/desktop-ffi/include/remoters_desktop.h`.
   - Implement and compile-verify `crates/desktop-engine` + `crates/desktop-ffi` (`staticlib` + `cdylib`) with full unit test coverage on both macOS (`mac-mini`) and Windows (`HOME-WIN11`), while keeping `crates/desktop` (GPUI) 100% green.
   - Native shells (`apps/macos` and `apps/windows`) build against `remoters_desktop.h` and verify UI/layout/fixtures/rendering.
2. **Phase 2 (Codec & Daemon Extraction)**:
   - Move `codec/`, `sharing.rs`, `viewer.rs` decode loop, `macos_service.rs`, and `windows_service.rs` cleanly into `crates/desktop-engine` and re-export them into `crates/desktop` so GPUI and native shells share a single implementation with zero code duplication.
3. **Phase 3 (Native Shell Cutover)**:
   - Switch release packaging (`release.yml`, `package-macos-native.sh`, `remoters.iss`) to ship native macOS/Windows shells once end-to-end live streaming, Coherence, Replay DVR, and daemon tests pass full parity.
