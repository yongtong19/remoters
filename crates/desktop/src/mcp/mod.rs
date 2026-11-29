//! Hybrid Computer-Use MCP Server (`remoters --mcp-stdio`) over pure JSON-RPC 2.0 stdin/stdout.

pub mod audit;
pub mod input;
pub mod protocol;
pub mod session_pool;
pub mod tools;
pub mod vision;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    runtime::Builder,
    sync::mpsc,
};

use crate::app::StartupOptions;

use self::{
    audit::AuditLogger,
    protocol::{
        ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, JSONRPC_VERSION,
        JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, MCP_PROTOCOL_VERSION,
    },
    session_pool::SessionPool,
};

const ENV_MCP_READONLY: &str = "REMOTERS_MCP_READONLY";
const ENV_MCP_AUDIT_LOG: &str = "REMOTERS_MCP_AUDIT_LOG";

/// Runtime configuration for the MCP stdio server.
#[derive(Clone, Debug)]
pub struct McpConfig {
    pub readonly: bool,
    pub audit_log_path: PathBuf,
    pub account_server: Option<String>,
}

impl McpConfig {
    pub fn from_startup(startup: &StartupOptions) -> Self {
        let env_readonly = std::env::var(ENV_MCP_READONLY).ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
        let audit_log_path = startup
            .mcp_audit_log
            .clone()
            .or_else(|| {
                std::env::var(ENV_MCP_AUDIT_LOG)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(AuditLogger::default_path);
        Self {
            readonly: startup.mcp_readonly || env_readonly,
            audit_log_path,
            account_server: startup.account_server.clone(),
        }
    }
}

/// Server state handling JSON-RPC 2.0 MCP messages.
pub struct McpServer {
    config: McpConfig,
    pool: Arc<SessionPool>,
    audit: Arc<AuditLogger>,
}

impl McpServer {
    pub fn new(config: McpConfig, notifier: mpsc::UnboundedSender<JsonRpcNotification>) -> Self {
        let pool = Arc::new(SessionPool::new(
            config.account_server.clone(),
            config.readonly,
            notifier,
        ));
        let audit = Arc::new(AuditLogger::new(config.audit_log_path.clone()));
        Self {
            config,
            pool,
            audit,
        }
    }

    /// Processes a single JSON-RPC 2.0 line and returns an optional response (notifications emit `None`).
    pub async fn handle_line(&self, line: &str) -> Option<JsonRpcResponse> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                return Some(JsonRpcResponse::err(
                    Value::Null,
                    ERR_PARSE,
                    format!("Parse error: {err}"),
                ));
            }
        };
        if req.jsonrpc != JSONRPC_VERSION {
            let id = req.id.unwrap_or(Value::Null);
            return Some(JsonRpcResponse::err(
                id,
                ERR_INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\".",
            ));
        }

        // JSON-RPC notifications omit `id` and expect no reply.
        let Some(id) = req.id else {
            return None;
        };

        let response = match req.method.as_str() {
            "initialize" => JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        },
                        "logging": {}
                    },
                    "serverInfo": {
                        "name": "remoters",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": format!(
                        "Remote.rs Hybrid Computer-Use MCP Server (readonly={}). Prefer get_ui_tree + click_element or screenshot(annotate_ui_tree=true) for accurate element targeting, and call request_human_help for 2FA/CAPTCHA/sensitive steps.",
                        self.config.readonly
                    ),
                }),
            ),
            "ping" => JsonRpcResponse::ok(id, json!({})),
            "tools/list" => JsonRpcResponse::ok(
                id,
                json!({
                    "tools": tools::tool_definitions(),
                }),
            ),
            "tools/call" => {
                let params = req.params.unwrap_or_else(|| json!({}));
                let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                    return Some(JsonRpcResponse::err(
                        id,
                        ERR_INVALID_PARAMS,
                        "tools/call requires string parameter `name`.",
                    ));
                };
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let outcome = tools::call_tool(
                    &self.pool,
                    &self.audit,
                    self.config.readonly,
                    tool_name,
                    &args,
                )
                .await;
                JsonRpcResponse::ok(id, outcome)
            }
            other => JsonRpcResponse::err(
                id,
                ERR_METHOD_NOT_FOUND,
                format!("Method not found: `{other}`."),
            ),
        };
        Some(response)
    }
}

/// Entrypoint for `remoters --mcp-stdio`.
pub fn run_mcp_stdio(startup: &StartupOptions) -> Result<()> {
    let config = McpConfig::from_startup(startup);
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("Failed to create Tokio runtime for MCP stdio server.")?;
    runtime.block_on(async move {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        serve_stdio(config, stdin, stdout).await
    })
}

async fn serve_stdio<R, W>(config: McpConfig, reader: R, mut writer: W) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<JsonRpcNotification>();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let notif_out = out_tx.clone();
    let notif_task = tokio::spawn(async move {
        while let Some(notif) = notif_rx.recv().await {
            if let Ok(line) = serde_json::to_string(&notif) {
                let _ = notif_out.send(line);
            }
        }
    });

    let write_task = tokio::spawn(async move {
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let server = McpServer::new(config, notif_tx);
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(resp) = server.handle_line(&line).await
            && let Ok(serialized) = serde_json::to_string(&resp)
            && out_tx.send(serialized).is_err()
        {
            break;
        }
    }

    drop(out_tx);
    drop(server);
    notif_task.abort();
    let _ = write_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn test_config(readonly: bool) -> (McpConfig, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "remoters-mcp-server-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let audit_path = dir.join("audit.jsonl");
        (
            McpConfig {
                readonly,
                audit_log_path: audit_path,
                account_server: None,
            },
            dir,
        )
    }

    #[tokio::test]
    async fn mcp_protocol_initialize_tools_list_readonly_and_audit() {
        let (cfg, dir) = test_config(true);
        let audit_path = cfg.audit_log_path.clone();
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = McpServer::new(cfg, tx);

        // 1. initialize
        let init_resp = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            )
            .await
            .expect("initialize response");
        assert!(init_resp.error.is_none());
        let init_result = init_resp.result.expect("init result");
        assert_eq!(init_result["serverInfo"]["name"], "remoters");
        assert_eq!(init_result["protocolVersion"], MCP_PROTOCOL_VERSION);

        // 2. notifications/initialized emits no response
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none()
        );

        // 3. ping
        let ping_resp = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
            .await
            .expect("ping response");
        assert!(ping_resp.error.is_none());

        // 4. tools/list returns all 20 tools across all 6 groups
        let list_resp = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .await
            .expect("tools/list response");
        let tools_arr = list_resp.result.unwrap()["tools"]
            .as_array()
            .unwrap()
            .clone();
        let names: Vec<&str> = tools_arr
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected in [
            "list_devices",
            "wake_device",
            "open_session",
            "close_session",
            "list_sessions",
            "list_displays",
            "switch_display",
            "set_privacy_screen",
            "get_ui_tree",
            "screenshot",
            "wait_for_change",
            "click_element",
            "mouse",
            "type_text",
            "hotkey",
            "clipboard_read",
            "clipboard_write",
            "send_files",
            "request_human_help",
            "resume_session",
        ] {
            assert!(
                names.contains(&expected),
                "tools/list missing expected tool `{expected}`"
            );
        }

        // 5. Read-only mode allows list_sessions and blocks mutating tools with structured error.
        let sessions_resp = server
            .handle_line(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_sessions","arguments":{}}}"#,
            )
            .await
            .expect("list_sessions response");
        assert_eq!(sessions_resp.result.unwrap()["isError"], false);

        for mutating in [
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mouse","arguments":{"session_id":"s1","action":"click","x":10,"y":10}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"clipboard_write","arguments":{"session_id":"s1","text":"secret-token"}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"wake_device","arguments":{"device_id":"d1"}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"send_files","arguments":{"session_id":"s1","paths":["/tmp/a"]}}}"#,
        ] {
            let resp = server.handle_line(mutating).await.expect("mutating resp");
            let res = resp.result.expect("tool result");
            assert_eq!(res["isError"], true);
            let txt = res["content"][0]["text"].as_str().unwrap();
            assert!(txt.contains("read-only mode"), "unexpected msg: {txt}");
        }

        // 6. Malformed JSON returns parse error (-32700) and unknown method returns -32601.
        let bad = server.handle_line("{broken").await.unwrap();
        assert_eq!(bad.error.unwrap().code, ERR_PARSE);
        let unknown = server
            .handle_line(r#"{"jsonrpc":"2.0","id":9,"method":"nonexistent/method"}"#)
            .await
            .unwrap();
        assert_eq!(unknown.error.unwrap().code, ERR_METHOD_NOT_FOUND);

        // 7. Audit log recorded calls and redacted clipboard text.
        let audit_raw = std::fs::read_to_string(&audit_path).expect("audit file written");
        assert!(!audit_raw.contains("secret-token"));
        assert!(audit_raw.contains("denied_readonly"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
