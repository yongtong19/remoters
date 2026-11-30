#ifndef REMOTERS_DESKTOP_H
#define REMOTERS_DESKTOP_H

/*
 * Remote.rs Native Desktop Engine C-ABI Contract
 *
 * Pure C11 header consumed by:
 *   - macOS native shell (SwiftPM C module `CRemotersDesktop` / SwiftUI + AppKit)
 *   - Windows native shell (C++20 Win32 + DirectComposition + Direct2D 1.3)
 *
 * Ownership & Thread-Safety Rules:
 *   1. All `remoters_*` functions are thread-safe unless explicitly noted.
 *   2. Strings returned via `char** out_*` are heap-allocated UTF-8 owned by the
 *      caller and MUST be freed with `remoters_string_free()`.
 *   3. `RemotersEvent` structs returned by `remoters_engine_poll_event()` MUST
 *      be freed with `remoters_event_free()`.
 *   4. `RemotersVideoFrame` structs acquired via `remoters_session_acquire_*()`
 *      keep the underlying GPU surface alive via `_rust_owner` (which owns the
 *      `+1` CoreFoundation retain on macOS or COM `AddRef` / NT `HANDLE` on
 *      Windows). `native_surface` and `native_aux_handle` are BORROWED pointers
 *      valid until `remoters_video_frame_release(&frame)` is called — callers
 *      MUST NOT call `CFRelease()`, COM `Release()`, or `CloseHandle()` on them
 *      directly (in Swift use `Unmanaged.fromOpaque(...).takeUnretainedValue()`;
 *      in C++ call `AddRef()` only if retaining past `remoters_video_frame_release`).
 *   5. `RemotersStaticOverlayFrame` structs MUST be released with
 *      `remoters_static_overlay_release()`.
 *   6. All `*_acquire_*` functions zero `*out_*` when `*out_has_new_frame == false`
 *      (or `*out_active == false`). All `*_free`, `*_release`, and `*_destroy`
 *      functions safely accept `NULL` and zero the struct (idempotent).
 *   7. `wake_callback(wake_user_data)` and `video_wake_callback(session_id,
 *      frame_source, video_wake_user_data)` may fire from any background
 *      Rust/Tokio or hardware-decode thread. Implementations MUST be fast and
 *      non-blocking (e.g., `dispatch_async` onto a dedicated GCD queue or
 *      `PostMessageW(hwnd, WM_APP_REMOTERS_WAKE, 0, 0)`) and MUST NOT call back
 *      into `remoters_*` synchronously inside the callback.
 *   8. `remoters_engine_shutdown()` synchronously silences BOTH `wake_callback`
 *      and `video_wake_callback` before returning, guaranteeing zero callback
 *      invocations after shutdown completes.
 */

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
  #if defined(REMOTERS_DESKTOP_FFI_DLL_EXPORT)
    #define REMOTERS_API __declspec(dllexport)
  #elif defined(REMOTERS_DESKTOP_FFI_DLL_IMPORT)
    #define REMOTERS_API __declspec(dllimport)
  #else
    #define REMOTERS_API
  #endif
#else
  #if defined(__GNUC__) || defined(__clang__)
    #define REMOTERS_API __attribute__((visibility("default")))
  #else
    #define REMOTERS_API
  #endif
#endif

/* ============================================================================
 * ABI Version & Status Codes
 * ============================================================================ */

#define REMOTERS_DESKTOP_ABI_VERSION 1u

typedef int32_t RemotersStatus;

enum {
    REMOTERS_OK                    = 0,
    REMOTERS_ERR_INVALID_ARG       = 1,
    REMOTERS_ERR_NULL_POINTER      = 2,
    REMOTERS_ERR_INVALID_UTF8      = 3,
    REMOTERS_ERR_ABI_MISMATCH      = 4,
    REMOTERS_ERR_NOT_FOUND         = 5,
    REMOTERS_ERR_INVALID_STATE     = 6,
    REMOTERS_ERR_NOT_SUPPORTED     = 7,
    REMOTERS_ERR_IO                = 8,
    REMOTERS_ERR_NETWORK           = 9,
    REMOTERS_ERR_AUTH              = 10,
    REMOTERS_ERR_TOTP_REQUIRED     = 11,
    REMOTERS_ERR_PERMISSION_DENIED = 12,
    REMOTERS_ERR_BUSY              = 13,
    REMOTERS_ERR_INTERNAL          = 14,
    REMOTERS_ERR_PANIC             = 15
};

/* ============================================================================
 * Core Enumerations (fixed-width uint32_t / uint8_t for ABI stability)
 * ============================================================================ */

typedef uint32_t RemotersThemePreference;
enum {
    REMOTERS_THEME_SYSTEM = 0,
    REMOTERS_THEME_LIGHT  = 1,
    REMOTERS_THEME_DARK   = 2
};

typedef uint32_t RemotersHostOs;
enum {
    REMOTERS_HOST_OS_UNKNOWN = 0,
    REMOTERS_HOST_OS_MACOS   = 1,
    REMOTERS_HOST_OS_WINDOWS = 2,
    REMOTERS_HOST_OS_LINUX   = 3
};

typedef uint32_t RemotersControlMode;
enum {
    REMOTERS_CONTROL_MODE_COLLABORATIVE     = 0,
    REMOTERS_CONTROL_MODE_SINGLE_CONTROLLER = 1
};

typedef uint8_t RemotersFramePacing;
enum {
    REMOTERS_PACING_LOW_LATENCY    = 0,
    REMOTERS_PACING_LOWEST_LATENCY = 0, /* alias for compatibility */
    REMOTERS_PACING_BALANCED       = 1
};

typedef uint8_t RemotersMouseButton;
enum {
    REMOTERS_MOUSE_LEFT   = 0,
    REMOTERS_MOUSE_RIGHT  = 1,
    REMOTERS_MOUSE_MIDDLE = 2
};

typedef uint8_t RemotersClipboardImageFormat;
enum {
    REMOTERS_CLIPBOARD_IMAGE_PNG  = 0,
    REMOTERS_CLIPBOARD_IMAGE_JPEG = 1,
    REMOTERS_CLIPBOARD_IMAGE_WEBP = 2,
    REMOTERS_CLIPBOARD_IMAGE_GIF  = 3,
    REMOTERS_CLIPBOARD_IMAGE_BMP  = 4,
    REMOTERS_CLIPBOARD_IMAGE_TIFF = 5
};

typedef uint32_t RemotersSurfaceKind;
enum {
    REMOTERS_SURFACE_NONE                       = 0,
    /* macOS: `native_surface` = borrowed CVPixelBufferRef, `native_aux_handle` = borrowed IOSurfaceRef (lifetime owned by `_rust_owner`) */
    REMOTERS_SURFACE_MACOS_CV_PIXEL_BUFFER      = 1,
    /* Windows: `native_surface` = borrowed ID3D11Texture2D*, `native_aux_handle` = optional borrowed DXGI NT HANDLE (lifetime owned by `_rust_owner`) */
    REMOTERS_SURFACE_WINDOWS_D3D11_TEXTURE2D    = 2,
    /* Windows cross-device fallback: `native_aux_handle` = borrowed DXGI NT HANDLE, `native_surface` = NULL (lifetime owned by `_rust_owner`) */
    REMOTERS_SURFACE_WINDOWS_DXGI_SHARED_HANDLE = 3,
    /* Software fallback: `cpu_bgra_data` / `cpu_bgra_len` / `cpu_bgra_stride` */
    REMOTERS_SURFACE_CPU_BGRA8                  = 4
};

typedef uint32_t RemotersFrameSource;
enum {
    REMOTERS_FRAME_SOURCE_LIVE   = 0,
    REMOTERS_FRAME_SOURCE_REWIND = 1
};

typedef uint32_t RemotersColorSpace;
enum {
    /* 8-bit SDR BT.709 / sRGB (`420f`/`420v` on macOS -> tag 1-13-1 sRGB; BGRA8 on Windows) */
    REMOTERS_COLOR_SPACE_SDR_SRGB_BT709 = 0,
    /* 10-bit HDR10 BT.2020 PQ ST.2084 (`x420` / P010 -> preserve PQ for Mini-LED XDR / HDR) */
    REMOTERS_COLOR_SPACE_HDR10_BT2020_PQ = 1
};

typedef uint32_t RemotersEventKind;
enum {
    REMOTERS_EVENT_NONE                         = 0,

    /* Account & Control Tower (100..199) */
    REMOTERS_EVENT_ACCOUNT_AUTH_BUSY            = 100,
    REMOTERS_EVENT_ACCOUNT_SIGNED_IN            = 101,
    REMOTERS_EVENT_ACCOUNT_SIGNED_OUT           = 102,
    REMOTERS_EVENT_ACCOUNT_TOTP_REQUIRED        = 103,
    REMOTERS_EVENT_ACCOUNT_AUTH_ERROR           = 104,
    REMOTERS_EVENT_ACCOUNT_DEVICES_UPDATED      = 105,
    REMOTERS_EVENT_ACCOUNT_DEVICES_SYNC_FAILED  = 106,
    REMOTERS_EVENT_ACCOUNT_DEVICE_REMOVED       = 107,
    REMOTERS_EVENT_ACCOUNT_RELAY_INFO_UPDATED   = 108,
    REMOTERS_EVENT_ACCOUNT_ACTION_ERROR         = 109,
    REMOTERS_EVENT_ACCOUNT_WOL_RESULT           = 110,
    REMOTERS_EVENT_ACCOUNT_DEVICE_CMD_RESULT    = 111,

    /* LAN Discovery (200..249) */
    REMOTERS_EVENT_DISCOVERY_HOSTS_UPDATED      = 200,

    /* Host Sharing & Background Daemon/Service IPC (250..299) */
    REMOTERS_EVENT_HOST_STATE_CHANGED           = 250,
    REMOTERS_EVENT_HOST_PEERS_CHANGED           = 251,
    REMOTERS_EVENT_HOST_APPROVALS_CHANGED       = 252,
    REMOTERS_EVENT_HOST_FILE_RECEIVED           = 253,
    REMOTERS_EVENT_HOST_ERROR                   = 254,
    REMOTERS_EVENT_SERVICE_SNAPSHOT_UPDATED     = 260,
    REMOTERS_EVENT_SERVICE_ACTION_FINISHED      = 261,

    /* Viewer Session & Media (300..399) */
    REMOTERS_EVENT_SESSION_STATE_CHANGED        = 300,
    REMOTERS_EVENT_SESSION_VIDEO_FRAME_READY    = 301,
    REMOTERS_EVENT_SESSION_STATIC_OVERLAY       = 302,
    REMOTERS_EVENT_SESSION_CURSOR_UPDATED       = 303,
    REMOTERS_EVENT_SESSION_HOST_DISPLAYS        = 304,
    REMOTERS_EVENT_SESSION_CLIPBOARD_RECEIVED   = 305,
    REMOTERS_EVENT_SESSION_CLIPBOARD_FILES      = 306,
    REMOTERS_EVENT_SESSION_MIC_STATUS_CHANGED   = 307,
    REMOTERS_EVENT_SESSION_PRIVACY_CHANGED      = 308,
    REMOTERS_EVENT_SESSION_TRANSFER_PROGRESS    = 309,
    REMOTERS_EVENT_SESSION_TRANSFER_FINISHED    = 310,
    REMOTERS_EVENT_SESSION_TELEMETRY_UPDATED    = 311,

    /* Instant Replay & In-Session Rewind (400..449) */
    REMOTERS_EVENT_REPLAY_STATUS_UPDATED        = 400,
    REMOTERS_EVENT_REPLAY_REWIND_FRAME_READY    = 401,
    REMOTERS_EVENT_REPLAY_CLIP_SAVED            = 402,
    REMOTERS_EVENT_REPLAY_CLIP_SAVE_FAILED      = 403,

    /* Coherence Mode (450..499) */
    REMOTERS_EVENT_COHERENCE_MODE_CHANGED       = 450,
    REMOTERS_EVENT_COHERENCE_WINDOWS_UPDATED    = 451,
    REMOTERS_EVENT_COHERENCE_APPS_LIST_UPDATED  = 452,

    /* Soft KVM & Sidecar (500..549) */
    REMOTERS_EVENT_KVM_STATE_CHANGED            = 500,
    REMOTERS_EVENT_SIDECAR_STATE_CHANGED        = 501,

    /* App Auto-Updater (550..599) */
    REMOTERS_EVENT_UPDATE_STATE_CHANGED         = 550,

    /* herdr-core Multi-Machine Coding Agent Console (600..649) */
    REMOTERS_EVENT_AGENT_MACHINES_UPDATED       = 600,
    REMOTERS_EVENT_AGENT_TERMINALS_UPDATED      = 601,
    REMOTERS_EVENT_AGENT_NOTIFICATION           = 602,
    REMOTERS_EVENT_AGENT_ATTACH_STATE           = 603,
    REMOTERS_EVENT_AGENT_FILE_PUT_RESULT        = 604
};

/* ============================================================================
 * Opaque Handles & C-ABI Structs
 * ============================================================================ */

typedef struct RemotersEngine RemotersEngine;

typedef void (*RemotersWakeCallback)(void* user_data);

/*
 * Dedicated high-frequency video/rewind wakeup callback invoked directly from
 * the decode mailbox WITHOUT holding the EventQueue mutex and with ZERO heap
 * or JSON allocations. Enables 120/144/360 Hz presentation on macOS (dedicated
 * GCD serial queue / `.common` RunLoop mode outside `NSEventTrackingRunLoopMode`)
 * and Windows (dedicated DirectFlip thread or `WM_APP_VIDEO_WAKE` inside modal
 * `WM_ENTERSIZEMOVE` drag loops).
 */
typedef void (*RemotersVideoWakeCallback)(
    uint64_t session_id,
    RemotersFrameSource frame_source,
    void* user_data
);

/*
 * High-throughput terminal PTY output callback for `herdr-core` attached
 * channels. Fired directly from the framed reader task with zero JSON or
 * base64 overhead; implementations MUST copy/enqueue `data[0..len]` quickly
 * without blocking or calling back into `remoters_*` synchronously.
 */
typedef void (*RemotersAgentOutputCallback)(
    uint64_t attach_id,
    const uint8_t* data,
    size_t len,
    void* user_data
);

typedef struct RemotersEngineConfig {
    /* Must equal REMOTERS_DESKTOP_ABI_VERSION. */
    uint32_t abi_version;
    /* Optional config directory override (UTF-8, NULL = platform default). */
    const char* config_dir;
    /* Optional Control Tower server URL override (UTF-8, NULL = persisted/default). */
    const char* account_server_url;
    /* Optional diagnostic log file path (UTF-8, NULL = disabled). */
    const char* debug_log_path;
    /* Optional wakeup callback invoked when UI/state events are queued. */
    RemotersWakeCallback wake_callback;
    /* Opaque pointer passed to `wake_callback`. */
    void* wake_user_data;
    /* Optional dedicated video/rewind frame wakeup callback (bypasses EventQueue). */
    RemotersVideoWakeCallback video_wake_callback;
    /* Opaque pointer passed to `video_wake_callback`. */
    void* video_wake_user_data;
    /*
     * Windows-only: optional caller-owned `ID3D11Device*` (created with
     * `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT`).
     * Rust calls `AddRef()` internally. Ignored on non-Windows targets.
     */
    void* d3d11_device;
} RemotersEngineConfig;

typedef struct RemotersEvent {
    uint64_t seq;
    uint32_t kind;       /* RemotersEventKind */
    uint64_t session_id; /* 0 for global / non-session events */
    char* payload_json;  /* Heap-allocated UTF-8 JSON or NULL; freed by remoters_event_free */
} RemotersEvent;

typedef struct RemotersVideoFrame {
    uint64_t session_id;
    uint64_t frame_seq;
    uint32_t width;
    uint32_t height;
    uint32_t surface_kind;     /* RemotersSurfaceKind */
    uint32_t frame_source;     /* RemotersFrameSource (LIVE or REWIND) */
    uint32_t color_space;      /* RemotersColorSpace */
    /* macOS: CVPixelBuffer FourCC (e.g. 0x34323066 '420f', 0x34323076 '420v', 0x78343230 'x420').
     * Windows: DXGI_FORMAT (e.g. 87 = DXGI_FORMAT_B8G8R8A8_UNORM, 104 = DXGI_FORMAT_P010). */
    uint32_t pixel_format;
    bool is_hdr;
    bool is_sdr_8bit;
    uint64_t timestamp_us;     /* Presentation or rewind timeline timestamp in microseconds */
    /* Zero-copy GPU handle (BORROWED pointer kept alive by `_rust_owner`; DO NOT release directly):
     *   macOS:   `CVPixelBufferRef` (valid until `remoters_video_frame_release`)
     *   Windows: `ID3D11Texture2D*` (valid until `remoters_video_frame_release`) */
    void* native_surface;
    /* Secondary platform handle (BORROWED pointer kept alive by `_rust_owner`; DO NOT close/release directly):
     *   macOS:   `IOSurfaceRef` (borrowed from `native_surface`, or NULL)
     *   Windows: optional DXGI NT shared `HANDLE` (valid until `remoters_video_frame_release`, or NULL) */
    void* native_aux_handle;
    /* Optional software fallback (only set when surface_kind == REMOTERS_SURFACE_CPU_BGRA8). */
    const uint8_t* cpu_bgra_data;
    size_t cpu_bgra_len;
    uint32_t cpu_bgra_stride;
    /* Opaque Rust ownership token. DO NOT MODIFY; freed by remoters_video_frame_release. */
    void* _rust_owner;
} RemotersVideoFrame;

typedef struct RemotersStaticPatchRect {
    uint16_t x;
    uint16_t y;
    uint16_t width;
    uint16_t height;
} RemotersStaticPatchRect;

typedef struct RemotersStaticOverlayFrame {
    uint64_t session_id;
    uint64_t generation;
    uint32_t width;
    uint32_t height;
    uint32_t stride_bytes; /* width * 4 (BGRA8) */
    const uint8_t* bgra_data;
    size_t bgra_len;
    const RemotersStaticPatchRect* dirty_rects;
    size_t dirty_rect_count;
    /* Opaque Rust ownership token. DO NOT MODIFY; freed by remoters_static_overlay_release. */
    void* _rust_owner;
} RemotersStaticOverlayFrame;

typedef struct RemotersGamepadInput {
    uint8_t slot;          /* 0..=3 */
    bool connected;
    uint16_t buttons;      /* Bitmask matching remoters_core::GamepadState */
    uint8_t left_trigger;
    uint8_t right_trigger;
    int16_t left_x;
    int16_t left_y;
    int16_t right_x;
    int16_t right_y;
} RemotersGamepadInput;

/* ============================================================================
 * Versioning, Memory & Diagnostics
 * ============================================================================ */

REMOTERS_API uint32_t remoters_abi_version(void);
REMOTERS_API const char* remoters_engine_version(void);
REMOTERS_API char* remoters_last_error_message(void);
REMOTERS_API void remoters_string_free(char* ptr);
REMOTERS_API void remoters_bytes_free(uint8_t* ptr, size_t len);
REMOTERS_API void remoters_event_free(RemotersEvent* event);
REMOTERS_API void remoters_video_frame_release(RemotersVideoFrame* frame);
REMOTERS_API void remoters_static_overlay_release(RemotersStaticOverlayFrame* overlay);

/* ============================================================================
 * CLI & Headless / Daemon / Service Entrypoint (Call before UI boot)
 * ============================================================================ */

/*
 * Parses process argv into a JSON object containing `action`, `ui_fixture`,
 * `theme_override`, `config_dir`, `account_server`, `connect`, `code`, `share`,
 * `view_only`, `privacy_screen`, etc.
 */
REMOTERS_API RemotersStatus remoters_parse_cli_args(
    int32_t argc,
    const char* const* argv,
    char** out_parsed_json
);

/*
 * Handles non-GUI modes (`--version`, `--help`, `--macos-daemon`, `--macos-agent`,
 * `--macos-install-service`, `--macos-uninstall-service`, `--windows-service`,
 * `--windows-service-worker`, `--windows-install-service`, `--windows-uninstall-service`,
 * `--linux-service`, `--headless`, `--mcp-stdio`, `--virtual-display-worker`).
 *
 * If `*out_handled == true`, the native shell MUST exit with `*out_exit_code`
 * without starting NSApplication / WinMain UI loops.
 */
REMOTERS_API RemotersStatus remoters_run_cli_mode(
    int32_t argc,
    const char* const* argv,
    bool* out_handled,
    int32_t* out_exit_code
);

/* ============================================================================
 * Engine Lifecycle, GPU Device Binding & Event Polling
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_engine_create(
    const RemotersEngineConfig* config,
    RemotersEngine** out_engine
);

REMOTERS_API RemotersStatus remoters_engine_shutdown(RemotersEngine* engine);
REMOTERS_API void remoters_engine_destroy(RemotersEngine* engine);

/*
 * Windows zero-copy GPU device sharing & device-lost recovery:
 *   - `set`: provides caller's `ID3D11Device*` (Rust AddRefs it) so HW decoders
 *     output `ID3D11Texture2D` directly onto the shell's DirectComposition device.
 *     Passing `NULL` safely clears/releases the stored device (e.g., on
 *     `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET` recovery before
 *     binding a newly created device).
 *   - `get`: returns an `AddRef()`'d `ID3D11Device*` (caller owns this COM ref
 *     and calls `Release()`, or NULL if none is bound).
 */
REMOTERS_API RemotersStatus remoters_engine_set_d3d11_device(
    RemotersEngine* engine,
    void* d3d11_device
);

REMOTERS_API RemotersStatus remoters_engine_get_d3d11_device(
    RemotersEngine* engine,
    void** out_d3d11_device
);

/*
 * Non-blocking event poll. Drain in a loop on the UI main thread whenever
 * `wake_callback` fires until `*out_has_event == false`.
 */
REMOTERS_API RemotersStatus remoters_engine_poll_event(
    RemotersEngine* engine,
    RemotersEvent* out_event,
    bool* out_has_event
);

/* ============================================================================
 * Settings, i18n, Theme, Discovery & Updater
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_settings_get_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_settings_update_json(
    RemotersEngine* engine,
    const char* patch_json
);

REMOTERS_API RemotersStatus remoters_i18n_get_locale(
    RemotersEngine* engine,
    char** out_locale_code
);

REMOTERS_API RemotersStatus remoters_i18n_set_locale(
    RemotersEngine* engine,
    const char* locale_code
);

REMOTERS_API RemotersStatus remoters_i18n_list_locales_json(
    char** out_json
);

REMOTERS_API RemotersStatus remoters_theme_get(
    RemotersEngine* engine,
    RemotersThemePreference* out_theme
);

REMOTERS_API RemotersStatus remoters_theme_set(
    RemotersEngine* engine,
    RemotersThemePreference theme
);

REMOTERS_API RemotersStatus remoters_network_local_addresses_json(
    char** out_json
);

REMOTERS_API RemotersStatus remoters_display_list_local_json(
    char** out_json
);

REMOTERS_API RemotersStatus remoters_discovery_refresh(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_discovery_get_hosts_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_update_check(
    RemotersEngine* engine,
    bool manual
);

REMOTERS_API RemotersStatus remoters_update_download_and_install(
    RemotersEngine* engine
);

/* ============================================================================
 * Account, Devices, Groups, WoL, TOTP & Heartbeat
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_account_get_state_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_account_sign_in(
    RemotersEngine* engine,
    const char* server_url,
    const char* username,
    const char* password,
    const char* totp_code_nullable
);

REMOTERS_API RemotersStatus remoters_account_register(
    RemotersEngine* engine,
    const char* server_url,
    const char* username,
    const char* password,
    const char* display_name_nullable,
    const char* invite_code_nullable
);

REMOTERS_API RemotersStatus remoters_account_sign_out(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_account_refresh_devices(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_account_delete_device(
    RemotersEngine* engine,
    const char* device_id
);

REMOTERS_API RemotersStatus remoters_account_wake_device(
    RemotersEngine* engine,
    const char* device_id,
    uint64_t* out_request_id
);

REMOTERS_API RemotersStatus remoters_account_send_device_command(
    RemotersEngine* engine,
    const char* device_id,
    const char* command_type,
    const char* payload_json_nullable,
    uint64_t* out_request_id
);

REMOTERS_API RemotersStatus remoters_account_trigger_heartbeat(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_account_totp_setup(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_account_totp_enable(
    RemotersEngine* engine,
    const char* code
);

REMOTERS_API RemotersStatus remoters_account_totp_disable(
    RemotersEngine* engine,
    const char* code
);

/* ============================================================================
 * Host Sharing & Background Daemon / Service IPC
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_host_start(
    RemotersEngine* engine,
    const char* config_json
);

REMOTERS_API RemotersStatus remoters_host_stop(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_host_get_state_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_host_rotate_pairing_code(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_host_set_control_mode(
    RemotersEngine* engine,
    RemotersControlMode control_mode
);

REMOTERS_API RemotersStatus remoters_host_set_privacy_screen(
    RemotersEngine* engine,
    bool enabled
);

REMOTERS_API RemotersStatus remoters_host_disconnect_peer(
    RemotersEngine* engine,
    const char* peer_addr_nullable
);

REMOTERS_API RemotersStatus remoters_host_respond_approval(
    RemotersEngine* engine,
    const char* request_id,
    bool approved,
    bool view_only
);

REMOTERS_API RemotersStatus remoters_service_poll_status(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_service_get_snapshot_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_service_install(
    RemotersEngine* engine,
    const char* config_json_nullable
);

REMOTERS_API RemotersStatus remoters_service_uninstall(
    RemotersEngine* engine
);

REMOTERS_API RemotersStatus remoters_service_send_command_json(
    RemotersEngine* engine,
    const char* service_request_json,
    char** out_response_json
);

/* ============================================================================
 * Viewer Session Lifecycle & Zero-Copy Frame Acquisition
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_session_open(
    RemotersEngine* engine,
    const char* connect_params_json,
    uint64_t* out_session_id
);

REMOTERS_API RemotersStatus remoters_session_close(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_reconnect(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_list_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_session_get_telemetry_json(
    RemotersEngine* engine,
    uint64_t session_id,
    char** out_json
);

/*
 * Acquires the latest decoded live video frame if `latest.frame_seq != last_seen_seq`.
 * Zero-copy: retains the native GPU surface inside `_rust_owner` and returns immediately.
 * Zeroes `*out_frame` whenever `*out_has_new_frame == false`.
 * Caller MUST call `remoters_video_frame_release(out_frame)` when `*out_has_new_frame == true`.
 */
REMOTERS_API RemotersStatus remoters_session_acquire_video_frame(
    RemotersEngine* engine,
    uint64_t session_id,
    uint64_t last_seen_seq,
    RemotersVideoFrame* out_frame,
    bool* out_has_new_frame
);

/*
 * Acquires the latest decoded Static-RGB lossless BGRA8 overlay when active.
 * On motion, `*out_active` becomes `false`, `*out_overlay` is zeroed, and the
 * engine frees 100% of overlay RAM.
 * Caller MUST call `remoters_static_overlay_release(out_overlay)` when `*out_active && *out_changed`.
 */
REMOTERS_API RemotersStatus remoters_session_acquire_static_overlay(
    RemotersEngine* engine,
    uint64_t session_id,
    uint64_t last_seen_generation,
    RemotersStaticOverlayFrame* out_overlay,
    bool* out_active,
    bool* out_changed
);

/* ============================================================================
 * Session Input, Cursor & Control Center Toggles
 *
 * Coordinate & Input Unit Conventions (matching `remoters_core::protocol`):
 *   - `x`, `y`: normalized remote desktop coordinates in `[0, 65535]`
 *     (`0` = left/top edge, `65535` = right/bottom edge).
 *   - `vk_code`: Windows Virtual-Key code (`VK_*`, valid range `1..=254`).
 *   - `vertical`, `horizontal` scroll deltas: signed 16-bit scroll units
 *     (`+` up/right, `-` down/left; 120 = one standard wheel detent).
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_session_send_pointer_move(
    RemotersEngine* engine,
    uint64_t session_id,
    uint16_t x,
    uint16_t y
);

REMOTERS_API RemotersStatus remoters_session_send_pointer_button(
    RemotersEngine* engine,
    uint64_t session_id,
    uint16_t x,
    uint16_t y,
    RemotersMouseButton button,
    bool down
);

REMOTERS_API RemotersStatus remoters_session_send_key(
    RemotersEngine* engine,
    uint64_t session_id,
    uint16_t vk_code,
    bool down
);

/*
 * Sends committed IME / Unicode text (UTF-8). The engine translates ASCII/keys
 * or delivers via clipboard/text fallback depending on host capabilities.
 */
REMOTERS_API RemotersStatus remoters_session_send_text_input(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* utf8_text
);

REMOTERS_API RemotersStatus remoters_session_send_scroll(
    RemotersEngine* engine,
    uint64_t session_id,
    uint16_t x,
    uint16_t y,
    int16_t vertical,
    int16_t horizontal
);

REMOTERS_API RemotersStatus remoters_session_send_release_all(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_send_gamepad(
    RemotersEngine* engine,
    uint64_t session_id,
    const RemotersGamepadInput* gamepad
);

REMOTERS_API RemotersStatus remoters_session_set_host_cursor_embedded(
    RemotersEngine* engine,
    uint64_t session_id,
    bool embedded
);

REMOTERS_API RemotersStatus remoters_session_get_cursor_json(
    RemotersEngine* engine,
    uint64_t session_id,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_session_set_audio_muted(
    RemotersEngine* engine,
    uint64_t session_id,
    bool muted
);

REMOTERS_API RemotersStatus remoters_session_set_mic_enabled(
    RemotersEngine* engine,
    uint64_t session_id,
    bool enabled
);

REMOTERS_API RemotersStatus remoters_session_set_remote_privacy(
    RemotersEngine* engine,
    uint64_t session_id,
    bool enabled
);

/* `bitrate_mbps == 0` selects Auto ABR. */
REMOTERS_API RemotersStatus remoters_session_set_bitrate(
    RemotersEngine* engine,
    uint64_t session_id,
    uint16_t bitrate_mbps
);

REMOTERS_API RemotersStatus remoters_session_set_frame_pacing(
    RemotersEngine* engine,
    uint64_t session_id,
    RemotersFramePacing pacing
);

REMOTERS_API RemotersStatus remoters_session_set_stream_quality_json(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* quality_json
);

REMOTERS_API RemotersStatus remoters_session_switch_display(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* display_id
);

REMOTERS_API RemotersStatus remoters_session_set_static_rgb_enabled(
    RemotersEngine* engine,
    uint64_t session_id,
    bool enabled
);

REMOTERS_API RemotersStatus remoters_session_send_clipboard_text(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* utf8_text
);

REMOTERS_API RemotersStatus remoters_session_send_clipboard_image(
    RemotersEngine* engine,
    uint64_t session_id,
    RemotersClipboardImageFormat format,
    const uint8_t* bytes,
    size_t len
);

/*
 * Sends local files to the remote host (drag-and-drop or clipboard file sync).
 * `paths_json` is a JSON array of UTF-8 absolute file paths.
 * `coherence_window_id == 0` targets the full desktop drop point `(drop_x, drop_y)`
 * normalized in `[0.0, 1.0]`.
 */
REMOTERS_API RemotersStatus remoters_session_send_files(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* paths_json,
    uint64_t coherence_window_id,
    bool has_drop_point,
    float drop_x,
    float drop_y,
    bool is_clipboard,
    uint64_t* out_transfer_id
);

REMOTERS_API RemotersStatus remoters_session_cancel_transfer(
    RemotersEngine* engine,
    uint64_t session_id,
    uint64_t transfer_id
);

/* ============================================================================
 * Instant Replay & In-Session Rewind (DVR)
 * ============================================================================ */

/* `preset_secs`: 0 = Off (0 bytes allocated), 30, 60, 120, or 300. */
REMOTERS_API RemotersStatus remoters_session_set_replay_preset(
    RemotersEngine* engine,
    uint64_t session_id,
    uint32_t preset_secs
);

REMOTERS_API RemotersStatus remoters_session_get_replay_status_json(
    RemotersEngine* engine,
    uint64_t session_id,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_session_save_replay_clip(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* output_dir_nullable
);

REMOTERS_API RemotersStatus remoters_session_rewind_enter(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_rewind_exit(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_rewind_seek(
    RemotersEngine* engine,
    uint64_t session_id,
    uint64_t position_us
);

REMOTERS_API RemotersStatus remoters_session_rewind_set_playing(
    RemotersEngine* engine,
    uint64_t session_id,
    bool playing
);

/*
 * Acquires the latest decoded rewind frame (`frame_source == REMOTERS_FRAME_SOURCE_REWIND`).
 * Same zero-copy GPU ownership rules as `remoters_session_acquire_video_frame`.
 */
REMOTERS_API RemotersStatus remoters_session_acquire_rewind_frame(
    RemotersEngine* engine,
    uint64_t session_id,
    uint64_t last_seen_seq,
    RemotersVideoFrame* out_frame,
    bool* out_has_new_frame
);

/* ============================================================================
 * Coherence Mode (Projected Native Windows & App Launcher)
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_session_coherence_set_enabled(
    RemotersEngine* engine,
    uint64_t session_id,
    bool enabled
);

REMOTERS_API RemotersStatus remoters_session_coherence_get_snapshot_json(
    RemotersEngine* engine,
    uint64_t session_id,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_session_coherence_list_apps(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_coherence_send_command_json(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* command_json
);

/* ============================================================================
 * Soft KVM & Sidecar Wireless Extended Display
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_kvm_get_topology_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_kvm_save_topology_json(
    RemotersEngine* engine,
    const char* topology_json
);

REMOTERS_API RemotersStatus remoters_kvm_set_enabled(
    RemotersEngine* engine,
    bool enabled
);

REMOTERS_API RemotersStatus remoters_kvm_get_state_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_session_sidecar_request_json(
    RemotersEngine* engine,
    uint64_t session_id,
    const char* spec_json
);

REMOTERS_API RemotersStatus remoters_session_sidecar_stop(
    RemotersEngine* engine,
    uint64_t session_id
);

REMOTERS_API RemotersStatus remoters_session_sidecar_get_state_json(
    RemotersEngine* engine,
    uint64_t session_id,
    char** out_json
);

/* ============================================================================
 * herdr-core Multi-Machine Coding Agent Console (Additive v1 Extension)
 * ============================================================================ */

REMOTERS_API RemotersStatus remoters_engine_set_agent_output_callback(
    RemotersEngine* engine,
    RemotersAgentOutputCallback callback,
    void* user_data
);

REMOTERS_API RemotersStatus remoters_agent_list_machines_json(
    RemotersEngine* engine,
    char** out_json
);

REMOTERS_API RemotersStatus remoters_agent_connect_machine(
    RemotersEngine* engine,
    const char* machine_id,
    const char* display_name,
    const char* address,
    const char* pairing_code,
    const char* relay_fallback_json_nullable
);

REMOTERS_API RemotersStatus remoters_agent_disconnect_machine(
    RemotersEngine* engine,
    const char* machine_id
);

REMOTERS_API RemotersStatus remoters_agent_run_terminal(
    RemotersEngine* engine,
    const char* machine_id,
    const char* params_json,
    char** out_terminal_json
);

REMOTERS_API RemotersStatus remoters_agent_attach_terminal(
    RemotersEngine* engine,
    const char* machine_id,
    const char* terminal_address,
    uint16_t cols,
    uint16_t rows,
    uint64_t* out_attach_id
);

REMOTERS_API RemotersStatus remoters_agent_detach_terminal(
    RemotersEngine* engine,
    uint64_t attach_id
);

REMOTERS_API RemotersStatus remoters_agent_send_bytes(
    RemotersEngine* engine,
    uint64_t attach_id,
    const uint8_t* data,
    size_t len,
    bool automatic_input
);

REMOTERS_API RemotersStatus remoters_agent_resize_terminal(
    RemotersEngine* engine,
    uint64_t attach_id,
    uint16_t cols,
    uint16_t rows
);

REMOTERS_API RemotersStatus remoters_agent_set_focus(
    RemotersEngine* engine,
    uint64_t attach_id,
    bool focused
);

REMOTERS_API RemotersStatus remoters_agent_interrupt_terminal(
    RemotersEngine* engine,
    const char* machine_id,
    const char* terminal_address
);

REMOTERS_API RemotersStatus remoters_agent_kill_terminal(
    RemotersEngine* engine,
    const char* machine_id,
    const char* terminal_address
);

REMOTERS_API RemotersStatus remoters_agent_remove_terminal(
    RemotersEngine* engine,
    const char* machine_id,
    const char* terminal_address
);

REMOTERS_API RemotersStatus remoters_agent_put_file(
    RemotersEngine* engine,
    const char* machine_id,
    const char* terminal_address,
    const char* local_file_path,
    uint64_t* out_request_id
);

#ifdef __cplusplus
}
#endif

#endif /* REMOTERS_DESKTOP_H */
