//! MCP tool schemas, read-only enforcement, audit logging, and execution dispatcher
//! across all 6 Hybrid Computer-Use tool groups.

use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use remoters_core::{UiTreeRequest, UiTreeScope};
use serde_json::{Value, json};

use crate::mcp::{
    audit::AuditLogger,
    input::parse_button,
    protocol::{image_content, text_content, tool_error, tool_ok, tool_ok_json},
    session_pool::{OpenSessionRequest, SessionPool},
    vision::{self, CropRegion},
};

/// Returns `true` when `tool_name` performs a mutating input, write, file, display, or power
/// action that must be refused in `--mcp-readonly` mode.
pub fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "wake_device"
            | "switch_display"
            | "set_privacy_screen"
            | "click_element"
            | "mouse"
            | "type_text"
            | "hotkey"
            | "clipboard_write"
            | "send_files"
            | "resume_session"
    )
}

/// Returns the complete MCP `tools/list` schema catalog for all 6 tool groups.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        // 1. Fleet & Power
        json!({
            "name": "list_devices",
            "description": "List online and offline Remote.rs fleet devices from the signed-in account server.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "wake_device",
            "description": "Send a Wake-on-LAN magic packet to wake an offline Remote.rs device.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device_id": { "type": "string", "description": "Target device ID." },
                    "mac_address": { "type": "string", "description": "Optional MAC address override." },
                    "broadcast_addr": { "type": "string", "description": "Optional broadcast IPv4 address." },
                    "relay_via_device_id": { "type": "string", "description": "Optional online peer device ID to relay WOL on LAN." }
                },
                "required": ["device_id"]
            }
        }),
        // 2. Session & Virtual Display
        json!({
            "name": "open_session",
            "description": "Open a headless QUIC/iroh computer-use session to a remote device (defaults to a sandboxed virtual display when available).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device_id": { "type": "string", "description": "Account device ID or device name." },
                    "address": { "type": "string", "description": "Optional direct IPv4:port address (for LAN connections without an account server)." },
                    "pairing_code": { "type": "string", "description": "Optional pairing code override." },
                    "display": { "type": "string", "description": "Target display: 'virtual' (default), 'primary', or specific display ID." },
                    "max_fps": { "type": "integer", "minimum": 30, "maximum": 360 },
                    "bitrate_mbps": { "type": "integer", "minimum": 5, "maximum": 150 }
                }
            }
        }),
        json!({
            "name": "close_session",
            "description": "Disconnect and clean up an active Remote.rs viewer session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "list_sessions",
            "description": "List all currently open Remote.rs MCP sessions and their safety/display state.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_displays",
            "description": "List physical and virtual displays exposed by the remote host for an active session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "switch_display",
            "description": "Switch the active captured display on the remote host (e.g. to a virtual sandbox display).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "display_id": { "type": "string", "description": "Display ID returned by list_displays." }
                },
                "required": ["session_id", "display_id"]
            }
        }),
        json!({
            "name": "set_privacy_screen",
            "description": "Enable or disable the host privacy screen (blanks the physical monitor while remote automation continues).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device_id": { "type": "string" },
                    "enabled": { "type": "boolean" }
                },
                "required": ["device_id", "enabled"]
            }
        }),
        // 3. Hybrid Observation
        json!({
            "name": "get_ui_tree",
            "description": "Query the native OS accessibility UI tree (AXUIElement on macOS, IUIAutomation on Windows) over QUIC AUX_UI_TREE.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "scope": { "type": "string", "enum": ["focused_window", "screen"], "default": "focused_window" },
                    "interactive_only": { "type": "boolean", "default": true },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 32, "default": 12 },
                    "max_nodes": { "type": "integer", "minimum": 1, "maximum": 1024, "default": 256 }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "screenshot",
            "description": "Capture the latest decoded remote desktop frame as PNG or JPEG, optionally annotated with Set-of-Mark ([1], [2], ...) UI tree bounding boxes and element legend.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "annotate_ui_tree": { "type": "boolean", "default": false },
                    "region": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "width": { "type": "number" },
                            "height": { "type": "number" }
                        },
                        "required": ["x", "y", "width", "height"]
                    },
                    "max_width": { "type": "integer", "minimum": 64, "maximum": 3840 },
                    "format": { "type": "string", "enum": ["png", "jpeg"], "default": "png" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "wait_for_change",
            "description": "Wait until incoming video frames differ visually from the current baseline above threshold (or timeout).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 30000, "default": 5000 },
                    "region": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "width": { "type": "number" },
                            "height": { "type": "number" }
                        },
                        "required": ["x", "y", "width", "height"]
                    },
                    "threshold": { "type": "number", "minimum": 0.001, "maximum": 1.0, "default": 0.01 }
                },
                "required": ["session_id"]
            }
        }),
        // 4. Input Control
        json!({
            "name": "click_element",
            "description": "Click a UI element by its numeric ID from get_ui_tree or Set-of-Mark screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "element_id": { "type": "integer", "minimum": 1 },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "double_click": { "type": "boolean", "default": false }
                },
                "required": ["session_id", "element_id"]
            }
        }),
        json!({
            "name": "mouse",
            "description": "Inject mouse movement, click, double_click, right_click, drag, or scroll using pixel or normalized 0..1 coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["move", "click", "double_click", "right_click", "drag", "scroll"] },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "end_x": { "type": "number" },
                    "end_y": { "type": "number" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "scroll_y": { "type": "integer", "default": 0 },
                    "scroll_x": { "type": "integer", "default": 0 },
                    "normalized": { "type": "boolean" }
                },
                "required": ["session_id", "action", "x", "y"]
            }
        }),
        json!({
            "name": "type_text",
            "description": "Type text on the remote host (uses direct key injection for short ASCII and clipboard+paste for Unicode/CJK safety).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["session_id", "text"]
            }
        }),
        json!({
            "name": "hotkey",
            "description": "Press and release a keyboard shortcut chord (e.g. ['Ctrl', 'C'], ['Cmd', 'Space'], ['Alt', 'Tab']).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "keys": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": 8
                    }
                },
                "required": ["session_id", "keys"]
            }
        }),
        // 5. Clipboard & Files
        json!({
            "name": "clipboard_read",
            "description": "Read the latest synchronized clipboard content received from the remote host.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "clipboard_write",
            "description": "Write UTF-8 text to the remote host clipboard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["session_id", "text"]
            }
        }),
        json!({
            "name": "send_files",
            "description": "Transfer local files to the remote host over QUIC AUX_FILE_BATCH with optional normalized drop_point.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1
                    },
                    "drop_point": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                            "y": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
                        },
                        "required": ["x", "y"]
                    }
                },
                "required": ["session_id", "paths"]
            }
        }),
        // 6. Human-in-the-Loop & Safety
        json!({
            "name": "request_human_help",
            "description": "Pause agent input on the session and notify the human operator to take over (e.g. for 2FA, CAPTCHA, or sensitive approval).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["session_id", "reason"]
            }
        }),
        json!({
            "name": "resume_session",
            "description": "Resume agent input on a previously paused session once the human operator is done.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
    ]
}

/// Dispatches an MCP `tools/call` invocation with read-only enforcement and JSONL audit logging.
pub async fn call_tool(
    pool: &SessionPool,
    audit: &AuditLogger,
    readonly: bool,
    name: &str,
    args: &Value,
) -> Value {
    let started = Instant::now();
    if readonly && is_mutating_tool(name) {
        let msg = format!(
            "Refused: tool `{name}` is blocked because the MCP server is running in read-only mode (--mcp-readonly / REMOTERS_MCP_READONLY=1)."
        );
        audit.record(
            name,
            args,
            "denied_readonly",
            Some(&msg),
            started.elapsed().as_millis() as u64,
        );
        return tool_error(msg);
    }

    let result = dispatch_inner(pool, name, args).await;
    let duration_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(value) => {
            audit.record(name, args, "ok", None, duration_ms);
            value
        }
        Err(err) => {
            let msg = format!("{err:#}");
            audit.record(name, args, "error", Some(&msg), duration_ms);
            tool_error(msg)
        }
    }
}

async fn dispatch_inner(pool: &SessionPool, name: &str, args: &Value) -> Result<Value> {
    match name {
        "list_devices" => {
            let devices = pool.list_devices().await?;
            Ok(tool_ok_json(&json!({ "devices": devices })))
        }
        "wake_device" => {
            let device_id = required_str(args, "device_id")?;
            let mac_address = optional_str(args, "mac_address");
            let broadcast_addr = optional_str(args, "broadcast_addr");
            let relay_via_device_id = optional_str(args, "relay_via_device_id");
            let resp = pool
                .wake_device(device_id, mac_address, broadcast_addr, relay_via_device_id)
                .await?;
            Ok(tool_ok_json(&serde_json::to_value(resp)?))
        }
        "open_session" => {
            let req = OpenSessionRequest {
                device_id: optional_str(args, "device_id"),
                address: optional_str(args, "address"),
                pairing_code: optional_str(args, "pairing_code"),
                display: optional_str(args, "display"),
                max_fps: args
                    .get("max_fps")
                    .and_then(Value::as_u64)
                    .map(|v| v as u16),
                bitrate_mbps: args
                    .get("bitrate_mbps")
                    .and_then(Value::as_u64)
                    .map(|v| v as u16),
            };
            let summary = pool.open_session(req).await?;
            Ok(tool_ok_json(&serde_json::to_value(summary)?))
        }
        "close_session" => {
            let session_id = required_str(args, "session_id")?;
            pool.close_session(session_id).await?;
            Ok(tool_ok_json(
                &json!({ "closed": true, "session_id": session_id }),
            ))
        }
        "list_sessions" => {
            let sessions = pool.list_sessions().await;
            Ok(tool_ok_json(&json!({ "sessions": sessions })))
        }
        "list_displays" => {
            let session_id = required_str(args, "session_id")?;
            let (displays, active_id) = pool.list_displays(session_id).await?;
            Ok(tool_ok_json(&json!({
                "session_id": session_id,
                "active_display_id": active_id,
                "displays": displays,
            })))
        }
        "switch_display" => {
            let session_id = required_str(args, "session_id")?;
            let display_id = required_str(args, "display_id")?.to_owned();
            pool.switch_display(session_id, display_id.clone()).await?;
            Ok(tool_ok_json(&json!({
                "ok": true,
                "session_id": session_id,
                "display_id": display_id,
            })))
        }
        "set_privacy_screen" => {
            let device_id = required_str(args, "device_id")?;
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| anyhow!("Missing boolean parameter `enabled`."))?;
            let resp = pool.set_privacy_screen(device_id, enabled).await?;
            Ok(tool_ok_json(&serde_json::to_value(resp)?))
        }
        "get_ui_tree" => {
            let session_id = required_str(args, "session_id")?;
            let scope = match optional_str(args, "scope").as_deref() {
                None | Some("focused_window") => UiTreeScope::FocusedWindow,
                Some("screen") => UiTreeScope::Screen,
                Some(other) => bail!("Invalid scope `{other}`; expected focused_window or screen."),
            };
            let defaults = UiTreeRequest::default();
            let req = UiTreeRequest {
                scope,
                interactive_only: args
                    .get("interactive_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.interactive_only),
                max_depth: args
                    .get("max_depth")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u64::from(u8::MAX)) as u8)
                    .unwrap_or(defaults.max_depth),
                max_nodes: args
                    .get("max_nodes")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u64::from(u16::MAX)) as u16)
                    .unwrap_or(defaults.max_nodes),
            }
            .clamped();
            let snapshot = pool.get_ui_tree(session_id, req).await?;
            Ok(tool_ok_json(&serde_json::to_value(snapshot)?))
        }
        "screenshot" => {
            let session_id = required_str(args, "session_id")?;
            let annotate = args
                .get("annotate_ui_tree")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let region = parse_optional_region(args.get("region"))?;
            let max_width = args
                .get("max_width")
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let format = optional_str(args, "format")
                .unwrap_or_else(|| "png".to_owned())
                .to_ascii_lowercase();

            let frame = pool.latest_frame(session_id).await?;
            let mut img = frame.rgba.clone();

            let ui_snapshot = if annotate {
                pool.get_ui_tree(session_id, UiTreeRequest::default())
                    .await
                    .ok()
            } else {
                None
            };

            if let Some(ref snap) = ui_snapshot {
                vision::annotate_set_of_mark(&mut img, snap);
            }
            if let Some(crop) = region {
                img = vision::crop_rgba(&img, crop)?;
            }
            if let Some(mw) = max_width {
                img = vision::downscale_to_max_width(img, mw);
            }

            let (encoded_bytes, mime_type) = match format.as_str() {
                "png" => (vision::encode_png(&img)?, "image/png"),
                "jpeg" | "jpg" => (vision::encode_jpeg(&img)?, "image/jpeg"),
                other => bail!("Unsupported screenshot format `{other}`; expected png or jpeg."),
            };
            let b64 = vision::encode_base64(&encoded_bytes);
            let mut content = vec![image_content(b64, mime_type)];
            let mut meta_text = format!(
                "Screenshot {}x{} (source {}x{}, seq={}, format={})",
                img.width(),
                img.height(),
                frame.width,
                frame.height,
                frame.sequence,
                format
            );
            if let Some(ref snap) = ui_snapshot {
                meta_text.push('\n');
                meta_text.push_str(&vision::format_element_legend(snap));
            }
            content.push(text_content(meta_text));
            Ok(tool_ok(content))
        }
        "wait_for_change" => {
            let session_id = required_str(args, "session_id")?;
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(5_000);
            let region = parse_optional_region(args.get("region"))?;
            let threshold = args
                .get("threshold")
                .and_then(Value::as_f64)
                .unwrap_or(0.01) as f32;
            let result = pool
                .wait_for_change(session_id, timeout_ms, region, threshold)
                .await?;
            Ok(tool_ok_json(&result))
        }
        "click_element" => {
            let session_id = required_str(args, "session_id")?;
            let element_id = args
                .get("element_id")
                .and_then(Value::as_u64)
                .ok_or_else(|| anyhow!("Missing integer parameter `element_id`."))?
                as u32;
            let button = parse_button(args.get("button").and_then(Value::as_str))?;
            let double_click = args
                .get("double_click")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let result = pool
                .click_element(session_id, element_id, button, double_click)
                .await?;
            Ok(tool_ok_json(&result))
        }
        "mouse" => {
            let session_id = required_str(args, "session_id")?;
            let action = required_str(args, "action")?;
            let x = required_f64(args, "x")?;
            let y = required_f64(args, "y")?;
            let end_x = args.get("end_x").and_then(Value::as_f64);
            let end_y = args.get("end_y").and_then(Value::as_f64);
            let button = parse_button(args.get("button").and_then(Value::as_str))?;
            let scroll_y = args
                .get("scroll_y")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            let scroll_x = args
                .get("scroll_x")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            let normalized = args.get("normalized").and_then(Value::as_bool);
            let result = pool
                .mouse_action(
                    session_id, action, x, y, end_x, end_y, button, scroll_y, scroll_x, normalized,
                )
                .await?;
            Ok(tool_ok_json(&result))
        }
        "type_text" => {
            let session_id = required_str(args, "session_id")?;
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing string parameter `text`."))?;
            let result = pool.type_text(session_id, text).await?;
            Ok(tool_ok_json(&result))
        }
        "hotkey" => {
            let session_id = required_str(args, "session_id")?;
            let keys_arr = args
                .get("keys")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("Missing array parameter `keys`."))?;
            let mut keys = Vec::with_capacity(keys_arr.len());
            for item in keys_arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| anyhow!("Every item in `keys` must be a string."))?;
                keys.push(s.to_owned());
            }
            let result = pool.hotkey(session_id, &keys).await?;
            Ok(tool_ok_json(&result))
        }
        "clipboard_read" => {
            let session_id = required_str(args, "session_id")?;
            let result = pool.clipboard_read(session_id).await?;
            Ok(tool_ok_json(&result))
        }
        "clipboard_write" => {
            let session_id = required_str(args, "session_id")?;
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing string parameter `text`."))?
                .to_owned();
            let result = pool.clipboard_write(session_id, text).await?;
            Ok(tool_ok_json(&result))
        }
        "send_files" => {
            let session_id = required_str(args, "session_id")?;
            let arr = args
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("Missing array parameter `paths`."))?;
            let mut paths = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| anyhow!("Every item in `paths` must be a string."))?;
                paths.push(s.to_owned());
            }
            let drop_point = if let Some(dp) = args.get("drop_point") {
                if dp.is_null() {
                    None
                } else {
                    let x = required_f64(dp, "x")? as f32;
                    let y = required_f64(dp, "y")? as f32;
                    Some((x, y))
                }
            } else {
                None
            };
            let result = pool.send_files(session_id, &paths, drop_point).await?;
            Ok(tool_ok_json(&result))
        }
        "request_human_help" => {
            let session_id = required_str(args, "session_id")?;
            let reason = required_str(args, "reason")?;
            let result = pool.request_human_help(session_id, reason).await?;
            Ok(tool_ok_json(&result))
        }
        "resume_session" => {
            let session_id = required_str(args, "session_id")?;
            let result = pool.resume_session(session_id).await?;
            Ok(tool_ok_json(&result))
        }
        other => bail!("Unknown MCP tool `{other}`."),
    }
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing required string parameter `{key}`."))
}

fn optional_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn required_f64(args: &Value, key: &str) -> Result<f64> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| anyhow!("Missing required numeric parameter `{key}`."))
}

fn parse_optional_region(value: Option<&Value>) -> Result<Option<CropRegion>> {
    let Some(val) = value else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(CropRegion {
        x: required_f64(val, "x")?,
        y: required_f64(val, "y")?,
        width: required_f64(val, "width")?,
        height: required_f64(val, "height")?,
    }))
}
