#include "remoters_desktop.h"

#ifndef REMOTERS_LINKED_RUST_FFI

#include <stdlib.h>
#include <string.h>

struct RemotersEngine {
    RemotersThemePreference theme;
    char locale[16];
    RemotersWakeCallback wake_cb;
    void* wake_user_data;
    RemotersVideoWakeCallback video_wake_cb;
    void* video_wake_user_data;
    RemotersAgentOutputCallback agent_output_cb;
    void* agent_output_user_data;
    uint64_t next_session_id;
    uint64_t next_attach_id;
};

static char* dup_cstr(const char* s) {
    if (!s) return NULL;
    size_t len = strlen(s);
    char* out = (char*)malloc(len + 1);
    if (out) {
        memcpy(out, s, len + 1);
    }
    return out;
}

uint32_t remoters_abi_version(void) { return REMOTERS_DESKTOP_ABI_VERSION; }
const char* remoters_engine_version(void) { return "0.4.1-stub"; }
char* remoters_last_error_message(void) { return NULL; }
void remoters_string_free(char* ptr) { free(ptr); }
void remoters_bytes_free(uint8_t* ptr, size_t len) { (void)len; free(ptr); }

void remoters_event_free(RemotersEvent* event) {
    if (!event) return;
    free(event->payload_json);
    event->payload_json = NULL;
}

void remoters_video_frame_release(RemotersVideoFrame* frame) {
    if (!frame) return;
    memset(frame, 0, sizeof(*frame));
}

void remoters_static_overlay_release(RemotersStaticOverlayFrame* overlay) {
    if (!overlay) return;
    memset(overlay, 0, sizeof(*overlay));
}

RemotersStatus remoters_parse_cli_args(int32_t argc, const char* const* argv, char** out_parsed_json) {
    (void)argc; (void)argv;
    if (!out_parsed_json) return REMOTERS_ERR_NULL_POINTER;
    *out_parsed_json = dup_cstr("{}");
    return REMOTERS_OK;
}

RemotersStatus remoters_run_cli_mode(int32_t argc, const char* const* argv, bool* out_handled, int32_t* out_exit_code) {
    (void)argc; (void)argv;
    if (out_handled) *out_handled = false;
    if (out_exit_code) *out_exit_code = 0;
    return REMOTERS_OK;
}

RemotersStatus remoters_engine_create(const RemotersEngineConfig* config, RemotersEngine** out_engine) {
    if (!config || !out_engine) return REMOTERS_ERR_NULL_POINTER;
    if (config->abi_version != REMOTERS_DESKTOP_ABI_VERSION) return REMOTERS_ERR_ABI_MISMATCH;
    RemotersEngine* engine = (RemotersEngine*)calloc(1, sizeof(RemotersEngine));
    if (!engine) return REMOTERS_ERR_INTERNAL;
    engine->theme = REMOTERS_THEME_SYSTEM;
    strncpy(engine->locale, "en", sizeof(engine->locale) - 1);
    engine->wake_cb = config->wake_callback;
    engine->wake_user_data = config->wake_user_data;
    engine->video_wake_cb = config->video_wake_callback;
    engine->video_wake_user_data = config->video_wake_user_data;
    engine->next_session_id = 1;
    engine->next_attach_id = 1;
    *out_engine = engine;
    return REMOTERS_OK;
}

RemotersStatus remoters_engine_shutdown(RemotersEngine* engine) {
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    engine->wake_cb = NULL;
    engine->wake_user_data = NULL;
    engine->video_wake_cb = NULL;
    engine->video_wake_user_data = NULL;
    engine->agent_output_cb = NULL;
    engine->agent_output_user_data = NULL;
    return REMOTERS_OK;
}

void remoters_engine_destroy(RemotersEngine* engine) { free(engine); }
RemotersStatus remoters_engine_set_d3d11_device(RemotersEngine* engine, void* d3d11_device) { (void)engine; (void)d3d11_device; return REMOTERS_OK; }
RemotersStatus remoters_engine_get_d3d11_device(RemotersEngine* engine, void** out_d3d11_device) { (void)engine; if (out_d3d11_device) *out_d3d11_device = NULL; return REMOTERS_OK; }

RemotersStatus remoters_engine_poll_event(RemotersEngine* engine, RemotersEvent* out_event, bool* out_has_event) {
    if (!engine || !out_event || !out_has_event) return REMOTERS_ERR_NULL_POINTER;
    memset(out_event, 0, sizeof(*out_event));
    *out_has_event = false;
    return REMOTERS_OK;
}

RemotersStatus remoters_settings_get_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_settings_update_json(RemotersEngine* engine, const char* patch_json) { (void)engine; (void)patch_json; return REMOTERS_OK; }
RemotersStatus remoters_i18n_get_locale(RemotersEngine* engine, char** out_locale_code) { if (!engine || !out_locale_code) return REMOTERS_ERR_NULL_POINTER; *out_locale_code = dup_cstr(engine->locale); return REMOTERS_OK; }
RemotersStatus remoters_i18n_set_locale(RemotersEngine* engine, const char* locale_code) { if (!engine || !locale_code) return REMOTERS_ERR_NULL_POINTER; strncpy(engine->locale, locale_code, sizeof(engine->locale) - 1); return REMOTERS_OK; }
RemotersStatus remoters_i18n_list_locales_json(char** out_json) { if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("[\"en\",\"zh-CN\"]"); return REMOTERS_OK; }
RemotersStatus remoters_theme_get(RemotersEngine* engine, RemotersThemePreference* out_theme) { if (!engine || !out_theme) return REMOTERS_ERR_NULL_POINTER; *out_theme = engine->theme; return REMOTERS_OK; }
RemotersStatus remoters_theme_set(RemotersEngine* engine, RemotersThemePreference theme) { if (!engine) return REMOTERS_ERR_NULL_POINTER; engine->theme = theme; return REMOTERS_OK; }
RemotersStatus remoters_network_local_addresses_json(char** out_json) { if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("[]"); return REMOTERS_OK; }
RemotersStatus remoters_display_list_local_json(char** out_json) { if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("[]"); return REMOTERS_OK; }
RemotersStatus remoters_discovery_refresh(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_discovery_get_hosts_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("[]"); return REMOTERS_OK; }
RemotersStatus remoters_update_check(RemotersEngine* engine, bool manual) { (void)engine; (void)manual; return REMOTERS_OK; }
RemotersStatus remoters_update_download_and_install(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }

RemotersStatus remoters_account_get_state_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_account_sign_in(RemotersEngine* engine, const char* server_url, const char* username, const char* password, const char* totp) { (void)engine; (void)server_url; (void)username; (void)password; (void)totp; return REMOTERS_OK; }
RemotersStatus remoters_account_register(RemotersEngine* engine, const char* server_url, const char* username, const char* password, const char* display_name, const char* invite) { (void)engine; (void)server_url; (void)username; (void)password; (void)display_name; (void)invite; return REMOTERS_OK; }
RemotersStatus remoters_account_sign_out(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_account_refresh_devices(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_account_delete_device(RemotersEngine* engine, const char* device_id) { (void)engine; (void)device_id; return REMOTERS_OK; }
RemotersStatus remoters_account_wake_device(RemotersEngine* engine, const char* device_id, uint64_t* out_request_id) { (void)engine; (void)device_id; if (out_request_id) *out_request_id = 1; return REMOTERS_OK; }
RemotersStatus remoters_account_send_device_command(RemotersEngine* engine, const char* device_id, const char* command_type, const char* payload, uint64_t* out_request_id) { (void)engine; (void)device_id; (void)command_type; (void)payload; if (out_request_id) *out_request_id = 1; return REMOTERS_OK; }
RemotersStatus remoters_account_trigger_heartbeat(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_account_totp_setup(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_account_totp_enable(RemotersEngine* engine, const char* code) { (void)engine; (void)code; return REMOTERS_OK; }
RemotersStatus remoters_account_totp_disable(RemotersEngine* engine, const char* code) { (void)engine; (void)code; return REMOTERS_OK; }

RemotersStatus remoters_host_start(RemotersEngine* engine, const char* config_json) { (void)engine; (void)config_json; return REMOTERS_OK; }
RemotersStatus remoters_host_stop(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_host_get_state_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_host_rotate_pairing_code(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_host_set_control_mode(RemotersEngine* engine, RemotersControlMode control_mode) { (void)engine; (void)control_mode; return REMOTERS_OK; }
RemotersStatus remoters_host_set_privacy_screen(RemotersEngine* engine, bool enabled) { (void)engine; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_host_disconnect_peer(RemotersEngine* engine, const char* peer_addr) { (void)engine; (void)peer_addr; return REMOTERS_OK; }
RemotersStatus remoters_host_respond_approval(RemotersEngine* engine, const char* request_id, bool approved, bool view_only) { (void)engine; (void)request_id; (void)approved; (void)view_only; return REMOTERS_OK; }
RemotersStatus remoters_service_poll_status(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_service_get_snapshot_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_service_install(RemotersEngine* engine, const char* config_json) { (void)engine; (void)config_json; return REMOTERS_OK; }
RemotersStatus remoters_service_uninstall(RemotersEngine* engine) { (void)engine; return REMOTERS_OK; }
RemotersStatus remoters_service_send_command_json(RemotersEngine* engine, const char* req, char** out_resp) { (void)engine; (void)req; if (out_resp) *out_resp = dup_cstr("{}"); return REMOTERS_OK; }

RemotersStatus remoters_session_open(RemotersEngine* engine, const char* params, uint64_t* out_session_id) {
    (void)params;
    if (!engine || !out_session_id) return REMOTERS_ERR_NULL_POINTER;
    *out_session_id = engine->next_session_id++;
    return REMOTERS_OK;
}
RemotersStatus remoters_session_close(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_reconnect(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_list_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("[]"); return REMOTERS_OK; }
RemotersStatus remoters_session_get_telemetry_json(RemotersEngine* engine, uint64_t sid, char** out_json) { (void)engine; (void)sid; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_session_acquire_video_frame(RemotersEngine* engine, uint64_t sid, uint64_t last_seq, RemotersVideoFrame* out_frame, bool* out_has_new) {
    (void)engine; (void)sid; (void)last_seq;
    if (out_frame) memset(out_frame, 0, sizeof(*out_frame));
    if (out_has_new) *out_has_new = false;
    return REMOTERS_OK;
}
RemotersStatus remoters_session_acquire_static_overlay(RemotersEngine* engine, uint64_t sid, uint64_t last_gen, RemotersStaticOverlayFrame* out_overlay, bool* out_active, bool* out_changed) {
    (void)engine; (void)sid; (void)last_gen;
    if (out_overlay) memset(out_overlay, 0, sizeof(*out_overlay));
    if (out_active) *out_active = false;
    if (out_changed) *out_changed = false;
    return REMOTERS_OK;
}
RemotersStatus remoters_session_send_pointer_move(RemotersEngine* engine, uint64_t sid, uint16_t x, uint16_t y) { (void)engine; (void)sid; (void)x; (void)y; return REMOTERS_OK; }
RemotersStatus remoters_session_send_pointer_button(RemotersEngine* engine, uint64_t sid, uint16_t x, uint16_t y, RemotersMouseButton btn, bool down) { (void)engine; (void)sid; (void)x; (void)y; (void)btn; (void)down; return REMOTERS_OK; }
RemotersStatus remoters_session_send_key(RemotersEngine* engine, uint64_t sid, uint16_t vk, bool down) { (void)engine; (void)sid; (void)vk; (void)down; return REMOTERS_OK; }
RemotersStatus remoters_session_send_text_input(RemotersEngine* engine, uint64_t sid, const char* utf8) { (void)engine; (void)sid; (void)utf8; return REMOTERS_OK; }
RemotersStatus remoters_session_send_scroll(RemotersEngine* engine, uint64_t sid, uint16_t x, uint16_t y, int16_t v, int16_t h) { (void)engine; (void)sid; (void)x; (void)y; (void)v; (void)h; return REMOTERS_OK; }
RemotersStatus remoters_session_send_release_all(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_send_gamepad(RemotersEngine* engine, uint64_t sid, const RemotersGamepadInput* gp) { (void)engine; (void)sid; (void)gp; return REMOTERS_OK; }
RemotersStatus remoters_session_set_host_cursor_embedded(RemotersEngine* engine, uint64_t sid, bool embedded) { (void)engine; (void)sid; (void)embedded; return REMOTERS_OK; }
RemotersStatus remoters_session_get_cursor_json(RemotersEngine* engine, uint64_t sid, char** out_json) { (void)engine; (void)sid; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_session_set_audio_muted(RemotersEngine* engine, uint64_t sid, bool muted) { (void)engine; (void)sid; (void)muted; return REMOTERS_OK; }
RemotersStatus remoters_session_set_mic_enabled(RemotersEngine* engine, uint64_t sid, bool enabled) { (void)engine; (void)sid; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_session_set_remote_privacy(RemotersEngine* engine, uint64_t sid, bool enabled) { (void)engine; (void)sid; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_session_set_bitrate(RemotersEngine* engine, uint64_t sid, uint16_t mbps) { (void)engine; (void)sid; (void)mbps; return REMOTERS_OK; }
RemotersStatus remoters_session_set_frame_pacing(RemotersEngine* engine, uint64_t sid, RemotersFramePacing pacing) { (void)engine; (void)sid; (void)pacing; return REMOTERS_OK; }
RemotersStatus remoters_session_set_stream_quality_json(RemotersEngine* engine, uint64_t sid, const char* json) { (void)engine; (void)sid; (void)json; return REMOTERS_OK; }
RemotersStatus remoters_session_switch_display(RemotersEngine* engine, uint64_t sid, const char* id) { (void)engine; (void)sid; (void)id; return REMOTERS_OK; }
RemotersStatus remoters_session_set_static_rgb_enabled(RemotersEngine* engine, uint64_t sid, bool enabled) { (void)engine; (void)sid; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_session_send_clipboard_text(RemotersEngine* engine, uint64_t sid, const char* utf8) { (void)engine; (void)sid; (void)utf8; return REMOTERS_OK; }
RemotersStatus remoters_session_send_clipboard_image(RemotersEngine* engine, uint64_t sid, RemotersClipboardImageFormat fmt, const uint8_t* bytes, size_t len) { (void)engine; (void)sid; (void)fmt; (void)bytes; (void)len; return REMOTERS_OK; }
RemotersStatus remoters_session_send_files(RemotersEngine* engine, uint64_t sid, const char* paths, uint64_t wid, bool has_pt, float x, float y, bool is_clip, uint64_t* out_tid) {
    (void)engine; (void)sid; (void)paths; (void)wid; (void)has_pt; (void)x; (void)y; (void)is_clip;
    if (out_tid) *out_tid = 1;
    return REMOTERS_OK;
}
RemotersStatus remoters_session_cancel_transfer(RemotersEngine* engine, uint64_t sid, uint64_t tid) { (void)engine; (void)sid; (void)tid; return REMOTERS_OK; }

RemotersStatus remoters_session_set_replay_preset(RemotersEngine* engine, uint64_t sid, uint32_t secs) { (void)engine; (void)sid; (void)secs; return REMOTERS_OK; }
RemotersStatus remoters_session_get_replay_status_json(RemotersEngine* engine, uint64_t sid, char** out_json) { (void)engine; (void)sid; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_session_save_replay_clip(RemotersEngine* engine, uint64_t sid, const char* out_dir) { (void)engine; (void)sid; (void)out_dir; return REMOTERS_OK; }
RemotersStatus remoters_session_rewind_enter(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_rewind_exit(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_rewind_seek(RemotersEngine* engine, uint64_t sid, uint64_t pos_us) { (void)engine; (void)sid; (void)pos_us; return REMOTERS_OK; }
RemotersStatus remoters_session_rewind_set_playing(RemotersEngine* engine, uint64_t sid, bool playing) { (void)engine; (void)sid; (void)playing; return REMOTERS_OK; }
RemotersStatus remoters_session_acquire_rewind_frame(RemotersEngine* engine, uint64_t sid, uint64_t last_seq, RemotersVideoFrame* out_frame, bool* out_has_new) {
    (void)engine; (void)sid; (void)last_seq;
    if (out_frame) memset(out_frame, 0, sizeof(*out_frame));
    if (out_has_new) *out_has_new = false;
    return REMOTERS_OK;
}

RemotersStatus remoters_session_coherence_set_enabled(RemotersEngine* engine, uint64_t sid, bool enabled) { (void)engine; (void)sid; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_session_coherence_get_snapshot_json(RemotersEngine* engine, uint64_t sid, char** out_json) { (void)engine; (void)sid; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_session_coherence_list_apps(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_coherence_send_command_json(RemotersEngine* engine, uint64_t sid, const char* cmd) { (void)engine; (void)sid; (void)cmd; return REMOTERS_OK; }

RemotersStatus remoters_kvm_get_topology_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_kvm_save_topology_json(RemotersEngine* engine, const char* topo) { (void)engine; (void)topo; return REMOTERS_OK; }
RemotersStatus remoters_kvm_set_enabled(RemotersEngine* engine, bool enabled) { (void)engine; (void)enabled; return REMOTERS_OK; }
RemotersStatus remoters_kvm_get_state_json(RemotersEngine* engine, char** out_json) { (void)engine; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }
RemotersStatus remoters_session_sidecar_request_json(RemotersEngine* engine, uint64_t sid, const char* spec) { (void)engine; (void)sid; (void)spec; return REMOTERS_OK; }
RemotersStatus remoters_session_sidecar_stop(RemotersEngine* engine, uint64_t sid) { (void)engine; (void)sid; return REMOTERS_OK; }
RemotersStatus remoters_session_sidecar_get_state_json(RemotersEngine* engine, uint64_t sid, char** out_json) { (void)engine; (void)sid; if (!out_json) return REMOTERS_ERR_NULL_POINTER; *out_json = dup_cstr("{}"); return REMOTERS_OK; }

RemotersStatus remoters_engine_set_agent_output_callback(RemotersEngine* engine, RemotersAgentOutputCallback callback, void* user_data) {
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    engine->agent_output_cb = callback;
    engine->agent_output_user_data = callback ? user_data : NULL;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_list_machines_json(RemotersEngine* engine, char** out_json) {
    if (!engine || !out_json) return REMOTERS_ERR_NULL_POINTER;
    *out_json = dup_cstr("[]");
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_connect_machine(RemotersEngine* engine, const char* machine_id, const char* display_name, const char* address, const char* pairing_code, const char* relay_fallback_json_nullable) {
    (void)display_name; (void)address; (void)pairing_code; (void)relay_fallback_json_nullable;
    if (!engine || !machine_id) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_disconnect_machine(RemotersEngine* engine, const char* machine_id) {
    if (!engine || !machine_id) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_run_terminal(RemotersEngine* engine, const char* machine_id, const char* params_json, char** out_terminal_json) {
    (void)params_json;
    if (!engine || !machine_id || !out_terminal_json) return REMOTERS_ERR_NULL_POINTER;
    *out_terminal_json = dup_cstr("{}");
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_attach_terminal(RemotersEngine* engine, const char* machine_id, const char* terminal_address, uint16_t cols, uint16_t rows, uint64_t* out_attach_id) {
    (void)cols; (void)rows;
    if (!engine || !machine_id || !terminal_address || !out_attach_id) return REMOTERS_ERR_NULL_POINTER;
    *out_attach_id = engine->next_attach_id++;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_detach_terminal(RemotersEngine* engine, uint64_t attach_id) {
    (void)attach_id;
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_send_bytes(RemotersEngine* engine, uint64_t attach_id, const uint8_t* data, size_t len, bool automatic_input) {
    (void)attach_id; (void)automatic_input;
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    if (len > 0 && !data) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_resize_terminal(RemotersEngine* engine, uint64_t attach_id, uint16_t cols, uint16_t rows) {
    (void)attach_id; (void)cols; (void)rows;
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_set_focus(RemotersEngine* engine, uint64_t attach_id, bool focused) {
    (void)attach_id; (void)focused;
    if (!engine) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_interrupt_terminal(RemotersEngine* engine, const char* machine_id, const char* terminal_address) {
    if (!engine || !machine_id || !terminal_address) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_kill_terminal(RemotersEngine* engine, const char* machine_id, const char* terminal_address) {
    if (!engine || !machine_id || !terminal_address) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_remove_terminal(RemotersEngine* engine, const char* machine_id, const char* terminal_address) {
    if (!engine || !machine_id || !terminal_address) return REMOTERS_ERR_NULL_POINTER;
    return REMOTERS_OK;
}
RemotersStatus remoters_agent_put_file(RemotersEngine* engine, const char* machine_id, const char* terminal_address, const char* local_file_path, uint64_t* out_request_id) {
    if (!engine || !machine_id || !terminal_address || !local_file_path) return REMOTERS_ERR_NULL_POINTER;
    if (out_request_id) *out_request_id = 1;
    return REMOTERS_OK;
}

#endif /* !REMOTERS_LINKED_RUST_FFI */
