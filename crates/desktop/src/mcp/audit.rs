//! Local JSONL audit logger with automatic secret/PII redaction for MCP tool calls.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::{Map, Value, json};

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "pairing_code",
    "code",
    "token",
    "secret",
    "authorization",
    "api_key",
    "totp_code",
];

#[derive(Serialize)]
struct AuditEntry<'a> {
    timestamp_unix_ms: u64,
    tool: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<&'a str>,
    args: Value,
    status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    duration_ms: u64,
}

/// Thread-safe append-only JSONL audit log for MCP operations.
pub struct AuditLogger {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLogger {
    /// Creates an audit logger writing to `path` (creating parent directories on first write).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    /// Resolves the default audit log path under `<config_dir>/mcp-audit.jsonl`.
    pub fn default_path() -> PathBuf {
        remoters_core::account::app_config_dir()
            .unwrap_or_else(|_| std::env::temp_dir().join("remoters"))
            .join("mcp-audit.jsonl")
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends a sanitized JSONL entry for a completed or rejected MCP tool invocation.
    pub fn record(
        &self,
        tool: &str,
        raw_args: &Value,
        status: &str,
        error: Option<&str>,
        duration_ms: u64,
    ) {
        let session_id = raw_args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let device_id = raw_args
            .get("device_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sanitized = sanitize_args(tool, raw_args);
        let timestamp_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let entry = AuditEntry {
            timestamp_unix_ms,
            tool,
            session_id,
            device_id,
            args: sanitized,
            status,
            error,
            duration_ms,
        };
        let Ok(mut line) = serde_json::to_string(&entry) else {
            return;
        };
        line.push('\n');

        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut file) = opts.open(&self.path) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// Redacts sensitive arguments (passwords, pairing codes, raw clipboard contents, raw typed text)
/// before persisting to the local JSONL audit log.
pub fn sanitize_args(tool: &str, args: &Value) -> Value {
    match args {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, value) in map {
                let lower = key.to_ascii_lowercase();
                if SENSITIVE_KEYS
                    .iter()
                    .any(|k| lower == *k || lower.contains(k))
                {
                    out.insert(key.clone(), json!("[REDACTED]"));
                    continue;
                }
                if (tool == "clipboard_write" || tool == "type_text") && lower == "text" {
                    let char_len = value.as_str().map(|s| s.chars().count()).unwrap_or(0);
                    out.insert(key.clone(), json!({ "redacted": true, "chars": char_len }));
                    continue;
                }
                out.insert(key.clone(), sanitize_nested(value));
            }
            Value::Object(out)
        }
        other => sanitize_nested(other),
    }
}

fn sanitize_nested(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, val) in map {
                let lower = key.to_ascii_lowercase();
                if SENSITIVE_KEYS
                    .iter()
                    .any(|k| lower == *k || lower.contains(k))
                {
                    out.insert(key.clone(), json!("[REDACTED]"));
                } else {
                    out.insert(key.clone(), sanitize_nested(val));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_nested).collect()),
        Value::String(s) if s.len() > 256 => {
            let mut end = 256;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            Value::String(format!("{}…[truncated:{}B]", &s[..end], s.len()))
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_logger_redacts_secrets_and_writes_jsonl() {
        let dir = std::env::temp_dir().join(format!(
            "remoters-mcp-audit-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("audit.jsonl");
        let logger = AuditLogger::new(path.clone());

        logger.record(
            "clipboard_write",
            &json!({
                "session_id": "s-1",
                "text": "super-secret-password-123"
            }),
            "ok",
            None,
            12,
        );
        logger.record(
            "open_session",
            &json!({
                "device_id": "dev-42",
                "address": "127.0.0.1:47821",
                "pairing_code": "ABCD-1234-EFGH"
            }),
            "error",
            Some("connection refused"),
            55,
        );

        let raw = fs::read_to_string(&path).expect("read audit log");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(!raw.contains("super-secret-password-123"));
        assert!(!raw.contains("ABCD-1234-EFGH"));

        let first: Value = serde_json::from_str(lines[0]).expect("parse line 1");
        assert_eq!(first["tool"], "clipboard_write");
        assert_eq!(first["session_id"], "s-1");
        assert_eq!(first["args"]["text"]["redacted"], true);
        assert_eq!(first["args"]["text"]["chars"], 25);

        let second: Value = serde_json::from_str(lines[1]).expect("parse line 2");
        assert_eq!(second["device_id"], "dev-42");
        assert_eq!(second["args"]["pairing_code"], "[REDACTED]");
        assert_eq!(second["status"], "error");
        let _ = fs::remove_dir_all(&dir);
    }
}
