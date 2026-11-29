//! Structured native accessibility / UI tree wire protocol types for hybrid computer-use.

use std::{future::Future, pin::Pin, sync::Arc};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

/// Maximum serialized UTF-8 JSON size of a [`UiTreeRequest`] on the wire.
pub const MAX_UI_TREE_REQUEST_BYTES: usize = 4 * 1024;
/// Maximum serialized UTF-8 JSON size of a [`UiTreeSnapshot`] on the wire.
pub const MAX_UI_TREE_SNAPSHOT_BYTES: usize = 512 * 1024;
/// Maximum serialized UTF-8 size of an error message returned on `AUX_UI_TREE`.
pub const MAX_UI_TREE_ERROR_BYTES: usize = 2 * 1024;
/// Maximum allowed traversal depth in a [`UiTreeRequest`].
pub const MAX_UI_TREE_DEPTH: u8 = 32;
/// Maximum allowed node count in a [`UiTreeRequest`] or [`UiTreeSnapshot`].
pub const MAX_UI_TREE_NODES: u16 = 1024;

/// Default traversal depth when omitted in [`UiTreeRequest`].
pub const DEFAULT_UI_TREE_DEPTH: u8 = 12;
/// Default node cap when omitted in [`UiTreeRequest`].
pub const DEFAULT_UI_TREE_NODES: u16 = 256;

const MAX_NODE_STRING_BYTES: usize = 256;
const MAX_VALUE_STRING_BYTES: usize = 512;

fn default_true() -> bool {
    true
}

fn default_max_depth() -> u8 {
    DEFAULT_UI_TREE_DEPTH
}

fn default_max_nodes() -> u16 {
    DEFAULT_UI_TREE_NODES
}

/// Traversal scope requested by a viewer when inspecting the host accessibility tree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTreeScope {
    /// Inspect only the currently focused application / window (fast, default).
    #[default]
    FocusedWindow,
    /// Inspect top-level windows across the active screen.
    Screen,
}

/// Request sent from viewer to host over the `AUX_UI_TREE` QUIC bi-stream.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiTreeRequest {
    pub scope: UiTreeScope,
    #[serde(default = "default_true")]
    pub interactive_only: bool,
    #[serde(default = "default_max_depth")]
    pub max_depth: u8,
    #[serde(default = "default_max_nodes")]
    pub max_nodes: u16,
}

impl Default for UiTreeRequest {
    fn default() -> Self {
        Self {
            scope: UiTreeScope::FocusedWindow,
            interactive_only: true,
            max_depth: DEFAULT_UI_TREE_DEPTH,
            max_nodes: DEFAULT_UI_TREE_NODES,
        }
    }
}

impl UiTreeRequest {
    /// Validates request limits before sending or executing on the host.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_UI_TREE_DEPTH).contains(&self.max_depth),
            "UI tree max_depth ({}) must be between 1 and {MAX_UI_TREE_DEPTH}.",
            self.max_depth
        );
        ensure!(
            (1..=MAX_UI_TREE_NODES).contains(&self.max_nodes),
            "UI tree max_nodes ({}) must be between 1 and {MAX_UI_TREE_NODES}.",
            self.max_nodes
        );
        Ok(())
    }

    /// Clamps limits into valid wire bounds.
    pub fn clamped(mut self) -> Self {
        self.max_depth = self.max_depth.clamp(1, MAX_UI_TREE_DEPTH);
        self.max_nodes = self.max_nodes.clamp(1, MAX_UI_TREE_NODES);
        self
    }

    /// Serializes this request as UTF-8 JSON while enforcing [`MAX_UI_TREE_REQUEST_BYTES`].
    pub fn encode_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_UI_TREE_REQUEST_BYTES,
            "UI tree request JSON size ({}) out of range.",
            bytes.len()
        );
        Ok(bytes)
    }

    /// Deserializes and validates a UTF-8 JSON [`UiTreeRequest`].
    pub fn decode_json(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_UI_TREE_REQUEST_BYTES,
            "UI tree request payload size ({}) out of range.",
            bytes.len()
        );
        let req: Self = serde_json::from_slice(bytes)?;
        req.validate()?;
        Ok(req)
    }
}

/// Screen-space bounding box of a [`UiNode`] in host screen pixels (top-left origin).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl UiRect {
    /// Returns `true` when all coordinates are finite and dimensions are positive.
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    /// Returns the center point `(cx, cy)` in screen pixel coordinates.
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }
}

/// Single accessibility element inside a [`UiTreeSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiNode {
    pub id: u32,
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub bounds: UiRect,
    pub enabled: bool,
    pub focused: bool,
    pub interactive: bool,
}

impl UiNode {
    fn truncate_fields(&mut self) {
        truncate_utf8_in_place(&mut self.role, 64);
        truncate_utf8_in_place(&mut self.name, MAX_NODE_STRING_BYTES);
        if let Some(value) = self.value.as_mut() {
            truncate_utf8_in_place(value, MAX_VALUE_STRING_BYTES);
            if value.is_empty() {
                self.value = None;
            }
        }
        if !self.bounds.x.is_finite() {
            self.bounds.x = 0.0;
        }
        if !self.bounds.y.is_finite() {
            self.bounds.y = 0.0;
        }
        if !self.bounds.width.is_finite() || self.bounds.width < 0.0 {
            self.bounds.width = 0.0;
        }
        if !self.bounds.height.is_finite() || self.bounds.height < 0.0 {
            self.bounds.height = 0.0;
        }
    }
}

/// Snapshot of the host's native accessibility tree returned over `AUX_UI_TREE`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiTreeSnapshot {
    pub window_title: String,
    pub process_name: String,
    pub screen_width: u32,
    pub screen_height: u32,
    #[serde(default = "default_true")]
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub nodes: Vec<UiNode>,
}

impl Default for UiTreeSnapshot {
    fn default() -> Self {
        Self {
            window_title: String::new(),
            process_name: String::new(),
            screen_width: 0,
            screen_height: 0,
            supported: true,
            error: None,
            nodes: Vec::new(),
        }
    }
}

impl UiTreeSnapshot {
    /// Returns an empty snapshot marking UI tree inspection as unavailable on this host.
    pub fn unsupported(reason: impl Into<String>, screen_width: u32, screen_height: u32) -> Self {
        Self {
            window_title: String::new(),
            process_name: String::new(),
            screen_width,
            screen_height,
            supported: false,
            error: Some(reason.into()),
            nodes: Vec::new(),
        }
    }

    /// Clamps node count and field lengths so serialization stays bounded.
    pub fn sanitize(&mut self, max_nodes: u16) {
        truncate_utf8_in_place(&mut self.window_title, MAX_NODE_STRING_BYTES);
        truncate_utf8_in_place(&mut self.process_name, MAX_NODE_STRING_BYTES);
        if let Some(err) = self.error.as_mut() {
            truncate_utf8_in_place(err, MAX_VALUE_STRING_BYTES);
            if err.is_empty() {
                self.error = None;
            }
        }
        let limit = usize::from(max_nodes.min(MAX_UI_TREE_NODES));
        if self.nodes.len() > limit {
            self.nodes.truncate(limit);
        }
        for node in &mut self.nodes {
            node.truncate_fields();
        }
    }

    /// Serializes this snapshot as UTF-8 JSON while enforcing [`MAX_UI_TREE_SNAPSHOT_BYTES`].
    /// If the node list causes the serialized payload to exceed the wire cap, trailing nodes
    /// are dropped until it fits cleanly.
    pub fn encode_json(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() <= MAX_UI_TREE_SNAPSHOT_BYTES {
            return Ok(bytes);
        }
        let mut trimmed = self.clone();
        trimmed.sanitize(MAX_UI_TREE_NODES);
        loop {
            let encoded = serde_json::to_vec(&trimmed)?;
            if encoded.len() <= MAX_UI_TREE_SNAPSHOT_BYTES {
                return Ok(encoded);
            }
            if trimmed.nodes.is_empty() {
                anyhow::bail!(
                    "UI tree snapshot exceeds wire size limit ({MAX_UI_TREE_SNAPSHOT_BYTES} bytes)."
                );
            }
            let next_len = trimmed.nodes.len() / 2;
            trimmed.nodes.truncate(next_len);
        }
    }

    /// Deserializes and validates a UTF-8 JSON [`UiTreeSnapshot`].
    pub fn decode_json(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_UI_TREE_SNAPSHOT_BYTES,
            "UI tree snapshot payload size ({}) out of range.",
            bytes.len()
        );
        let snapshot: Self = serde_json::from_slice(bytes)?;
        ensure!(
            snapshot.nodes.len() <= usize::from(MAX_UI_TREE_NODES),
            "UI tree snapshot node count ({}) exceeds limit ({MAX_UI_TREE_NODES}).",
            snapshot.nodes.len()
        );
        Ok(snapshot)
    }

    /// Looks up a node by its assigned `id`.
    pub fn find_node(&self, element_id: u32) -> Option<&UiNode> {
        self.nodes.iter().find(|node| node.id == element_id)
    }
}

/// Async host-side callback invoked when a viewer requests a native UI tree snapshot over
/// `AUX_UI_TREE`.
pub type UiTreeHandler = Arc<
    dyn Fn(UiTreeRequest) -> Pin<Box<dyn Future<Output = Result<UiTreeSnapshot>> + Send>>
        + Send
        + Sync,
>;

fn truncate_utf8_in_place(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_tree_request_validation_and_roundtrip() {
        let req = UiTreeRequest {
            scope: UiTreeScope::Screen,
            interactive_only: false,
            max_depth: 16,
            max_nodes: 512,
        };
        let encoded = req.encode_json().expect("encode request");
        let decoded = UiTreeRequest::decode_json(&encoded).expect("decode request");
        assert_eq!(decoded, req);

        // Sparse JSON uses defaults.
        let sparse = UiTreeRequest::decode_json(b"{}").expect("sparse request");
        assert_eq!(sparse, UiTreeRequest::default());

        // Invalid limits are rejected.
        let zero_depth = UiTreeRequest {
            max_depth: 0,
            ..UiTreeRequest::default()
        };
        assert!(zero_depth.encode_json().is_err());

        let too_deep = UiTreeRequest {
            max_depth: MAX_UI_TREE_DEPTH + 1,
            ..UiTreeRequest::default()
        };
        assert!(too_deep.encode_json().is_err());

        let zero_nodes = UiTreeRequest {
            max_nodes: 0,
            ..UiTreeRequest::default()
        };
        assert!(zero_nodes.encode_json().is_err());

        let too_many_nodes = UiTreeRequest {
            max_nodes: MAX_UI_TREE_NODES + 1,
            ..UiTreeRequest::default()
        };
        assert!(too_many_nodes.encode_json().is_err());

        assert!(UiTreeRequest::decode_json(b"").is_err());
        assert!(UiTreeRequest::decode_json(&vec![b' '; MAX_UI_TREE_REQUEST_BYTES + 1]).is_err());
    }

    #[test]
    fn ui_tree_snapshot_roundtrip_and_size_cap() {
        let snapshot = UiTreeSnapshot {
            window_title: "Terminal — zsh".into(),
            process_name: "Terminal".into(),
            screen_width: 1920,
            screen_height: 1080,
            supported: true,
            error: None,
            nodes: vec![
                UiNode {
                    id: 1,
                    role: "button".into(),
                    name: "Submit".into(),
                    value: None,
                    bounds: UiRect {
                        x: 100.0,
                        y: 200.0,
                        width: 80.0,
                        height: 32.0,
                    },
                    enabled: true,
                    focused: false,
                    interactive: true,
                },
                UiNode {
                    id: 2,
                    role: "text_field".into(),
                    name: "Search".into(),
                    value: Some("hello".into()),
                    bounds: UiRect {
                        x: 20.0,
                        y: 40.0,
                        width: 300.0,
                        height: 28.0,
                    },
                    enabled: true,
                    focused: true,
                    interactive: true,
                },
            ],
        };
        let encoded = snapshot.encode_json().expect("encode snapshot");
        let decoded = UiTreeSnapshot::decode_json(&encoded).expect("decode snapshot");
        assert_eq!(decoded, snapshot);
        assert_eq!(
            decoded.find_node(1).map(|n| n.name.as_str()),
            Some("Submit")
        );
        assert_eq!(decoded.find_node(99), None);

        // Oversized snapshot automatically trims trailing nodes to fit wire limit.
        let huge = UiTreeSnapshot {
            window_title: "Huge".into(),
            process_name: "Test".into(),
            screen_width: 1920,
            screen_height: 1080,
            supported: true,
            error: None,
            nodes: (1..=1000)
                .map(|id| UiNode {
                    id,
                    role: "button".into(),
                    name: "X".repeat(400),
                    value: Some("Y".repeat(600)),
                    bounds: UiRect {
                        x: 0.0,
                        y: 0.0,
                        width: 10.0,
                        height: 10.0,
                    },
                    enabled: true,
                    focused: false,
                    interactive: true,
                })
                .collect(),
        };
        let encoded_huge = huge.encode_json().expect("encode oversized snapshot");
        assert!(encoded_huge.len() <= MAX_UI_TREE_SNAPSHOT_BYTES);
        let decoded_huge = UiTreeSnapshot::decode_json(&encoded_huge).expect("decode trimmed");
        assert!(decoded_huge.nodes.len() <= usize::from(MAX_UI_TREE_NODES));

        // Malformed or oversized decode is rejected.
        assert!(UiTreeSnapshot::decode_json(b"").is_err());
        assert!(UiTreeSnapshot::decode_json(&vec![b' '; MAX_UI_TREE_SNAPSHOT_BYTES + 1]).is_err());
    }

    #[test]
    fn ui_tree_unsupported_snapshot_roundtrip() {
        let snapshot = UiTreeSnapshot::unsupported("AT-SPI2 unavailable", 1920, 1080);
        assert!(!snapshot.supported);
        assert!(snapshot.nodes.is_empty());
        let encoded = snapshot.encode_json().expect("encode unsupported");
        let decoded = UiTreeSnapshot::decode_json(&encoded).expect("decode unsupported");
        assert_eq!(decoded, snapshot);
    }
}
