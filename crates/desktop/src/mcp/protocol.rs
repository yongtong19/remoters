//! Pure-Rust JSON-RPC 2.0 + Model Context Protocol (MCP) wire types and helpers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const JSONRPC_VERSION: &str = "2.0";
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
#[allow(dead_code)]
pub const ERR_INTERNAL: i64 = -32603;

#[derive(Clone, Debug, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: &'static str,
    pub method: String,
    pub params: Value,
}

impl JsonRpcNotification {
    pub fn log_message(level: &str, logger: &str, data: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            method: "notifications/message".to_owned(),
            params: json!({
                "level": level,
                "logger": logger,
                "data": data,
            }),
        }
    }
}

/// Builds an MCP `text` content item.
pub fn text_content(text: impl Into<String>) -> Value {
    json!({
        "type": "text",
        "text": text.into(),
    })
}

/// Builds an MCP `image` content item carrying base64-encoded PNG/JPEG bytes.
pub fn image_content(base64_data: String, mime_type: &str) -> Value {
    json!({
        "type": "image",
        "data": base64_data,
        "mimeType": mime_type,
    })
}

/// Builds a successful MCP `tools/call` result payload.
pub fn tool_ok(content: Vec<Value>) -> Value {
    json!({
        "content": content,
        "isError": false,
    })
}

/// Builds a successful MCP `tools/call` result with structured JSON rendered as pretty text.
pub fn tool_ok_json(payload: &Value) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string());
    tool_ok(vec![text_content(text)])
}

/// Builds an MCP `tools/call` error result (`isError: true`).
pub fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [text_content(message)],
        "isError": true,
    })
}
