//! Cross-platform Sidecar (wireless extended display) and Soft KVM (screen-edge
//! cursor/keyboard/clipboard crossing) protocol types and topology configuration.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::video::Format;

/// Maximum serialized JSON payload size for `AUX_KVM` control messages (32 KiB).
pub const MAX_KVM_MSG_BYTES: usize = 32 * 1024;
pub const MAX_PEER_ID_BYTES: usize = 128;
pub const MAX_PEER_LABEL_BYTES: usize = 128;
pub const MAX_PEER_ADDRESS_BYTES: usize = 256;
pub const MAX_DISPLAY_ID_BYTES: usize = 128;
pub const MAX_SIDECAR_MESSAGE_BYTES: usize = 512;
pub const MIN_SIDECAR_SCALE_FACTOR_X100: u16 = 50;
pub const MAX_SIDECAR_SCALE_FACTOR_X100: u16 = 400;
pub const MIN_SIDECAR_REFRESH_HZ: u16 = 24;
pub const MAX_SIDECAR_REFRESH_HZ: u16 = 360;

/// Spatial screen boundary used for Sidecar virtual display placement and Soft KVM
/// cursor-crossing topology.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl ScreenEdge {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    /// Returns the opposite boundary edge (e.g., exiting local `Right` enters peer `Left`).
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    /// Returns `true` for `Left` and `Right` edges (where crossing preserves Y ratio).
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
}

/// Requested wireless extended display specification sent from a Sidecar client to a host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SidecarDisplaySpec {
    pub width: u32,
    pub height: u32,
    pub scale_factor_x100: u16,
    pub refresh_hz: u16,
    pub placement: ScreenEdge,
}

impl SidecarDisplaySpec {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            Format::supports_dimensions(self.width, self.height),
            "Unsupported Sidecar display dimensions: {}x{}.",
            self.width,
            self.height
        );
        ensure!(
            (MIN_SIDECAR_SCALE_FACTOR_X100..=MAX_SIDECAR_SCALE_FACTOR_X100)
                .contains(&self.scale_factor_x100),
            "Unsupported Sidecar scale factor: {} (expected {}..={}).",
            self.scale_factor_x100,
            MIN_SIDECAR_SCALE_FACTOR_X100,
            MAX_SIDECAR_SCALE_FACTOR_X100
        );
        ensure!(
            (MIN_SIDECAR_REFRESH_HZ..=MAX_SIDECAR_REFRESH_HZ).contains(&self.refresh_hz),
            "Unsupported Sidecar refresh rate: {} Hz (expected {}..={}).",
            self.refresh_hz,
            MIN_SIDECAR_REFRESH_HZ,
            MAX_SIDECAR_REFRESH_HZ
        );
        Ok(())
    }

    /// Clamps and rounds dimensions/scale/refresh into a valid `SidecarDisplaySpec`.
    pub fn sanitized(
        width: u32,
        height: u32,
        scale_factor_x100: u16,
        refresh_hz: u16,
        placement: ScreenEdge,
    ) -> Result<Self> {
        let pref = crate::session::DisplayPreference::normalized(
            width,
            height,
            refresh_hz.clamp(MIN_SIDECAR_REFRESH_HZ, 120),
        )?;
        let spec = Self {
            width: u32::from(pref.width),
            height: u32::from(pref.height),
            scale_factor_x100: scale_factor_x100
                .clamp(MIN_SIDECAR_SCALE_FACTOR_X100, MAX_SIDECAR_SCALE_FACTOR_X100),
            refresh_hz: refresh_hz.clamp(MIN_SIDECAR_REFRESH_HZ, MAX_SIDECAR_REFRESH_HZ),
            placement,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Logical width in density-independent points.
    pub fn logical_width(&self) -> u32 {
        let scale = u32::from(self.scale_factor_x100.max(MIN_SIDECAR_SCALE_FACTOR_X100));
        self.width.saturating_mul(100) / scale
    }

    /// Logical height in density-independent points.
    pub fn logical_height(&self) -> u32 {
        let scale = u32::from(self.scale_factor_x100.max(MIN_SIDECAR_SCALE_FACTOR_X100));
        self.height.saturating_mul(100) / scale
    }
}

/// Configuration binding one fleet peer to a local screen edge in Soft KVM topology.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KvmPeerEdgeConfig {
    pub peer_id: String,
    pub peer_label: String,
    pub peer_address: String,
    pub edge: ScreenEdge,
    pub enabled: bool,
}

impl KvmPeerEdgeConfig {
    pub fn validate(&self) -> Result<()> {
        let peer_id = self.peer_id.trim();
        let peer_label = self.peer_label.trim();
        let peer_address = self.peer_address.trim();
        ensure!(
            !peer_id.is_empty() && peer_id.len() <= MAX_PEER_ID_BYTES,
            "KVM peer ID must be 1..={MAX_PEER_ID_BYTES} bytes."
        );
        ensure!(
            !peer_label.is_empty() && peer_label.len() <= MAX_PEER_LABEL_BYTES,
            "KVM peer label must be 1..={MAX_PEER_LABEL_BYTES} bytes."
        );
        ensure!(
            !peer_address.is_empty() && peer_address.len() <= MAX_PEER_ADDRESS_BYTES,
            "KVM peer address must be 1..={MAX_PEER_ADDRESS_BYTES} bytes."
        );
        Ok(())
    }
}

const fn default_fullscreen_guard() -> bool {
    true
}

/// Persistent Soft KVM spatial topology around the local machine.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KvmTopology {
    #[serde(default)]
    pub edges: Vec<KvmPeerEdgeConfig>,
    #[serde(default)]
    pub edge_lock_enabled: bool,
    #[serde(default = "default_fullscreen_guard")]
    pub fullscreen_guard: bool,
}

impl Default for KvmTopology {
    fn default() -> Self {
        Self {
            edges: Vec::new(),
            edge_lock_enabled: false,
            fullscreen_guard: true,
        }
    }
}

impl KvmTopology {
    /// Returns the enabled peer assigned to `edge`, if any.
    pub fn peer_for_edge(&self, edge: ScreenEdge) -> Option<&KvmPeerEdgeConfig> {
        self.edges
            .iter()
            .find(|entry| entry.edge == edge && entry.enabled)
    }

    /// Returns any configured peer (enabled or disabled) assigned to `edge`.
    pub fn slot_for_edge(&self, edge: ScreenEdge) -> Option<&KvmPeerEdgeConfig> {
        self.edges.iter().find(|entry| entry.edge == edge)
    }

    /// Assigns `config` to its edge, removing any prior binding on that edge or for the
    /// same `peer_id` on another edge.
    pub fn set_edge(&mut self, config: KvmPeerEdgeConfig) {
        self.edges
            .retain(|entry| entry.edge != config.edge && entry.peer_id != config.peer_id);
        self.edges.push(config);
    }

    /// Removes any peer bound to `edge`. Returns `true` if a slot was cleared.
    pub fn clear_edge(&mut self, edge: ScreenEdge) -> bool {
        let before = self.edges.len();
        self.edges.retain(|entry| entry.edge != edge);
        self.edges.len() != before
    }

    /// Returns `true` if at least one screen edge has an enabled peer.
    pub fn has_enabled_peers(&self) -> bool {
        self.edges.iter().any(|entry| entry.enabled)
    }

    pub fn validate(&self) -> Result<()> {
        let mut seen_edges = [false; 4];
        for entry in &self.edges {
            entry.validate()?;
            let idx = match entry.edge {
                ScreenEdge::Left => 0,
                ScreenEdge::Right => 1,
                ScreenEdge::Top => 2,
                ScreenEdge::Bottom => 3,
            };
            ensure!(
                !seen_edges[idx],
                "Duplicate KVM topology assignment for edge {:?}.",
                entry.edge
            );
            seen_edges[idx] = true;
        }
        Ok(())
    }
}

/// Framed JSON control messages carried on QUIC auxiliary stream `AUX_KVM = 13`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KvmControlMessage {
    SidecarRequest(SidecarDisplaySpec),
    SidecarAck {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    EnterEdge {
        entry_edge: ScreenEdge,
        normalized_pos: f32,
    },
    LeaveEdge {
        exit_edge: ScreenEdge,
        normalized_pos: f32,
    },
    EdgePing,
    EdgePong,
}

impl KvmControlMessage {
    /// Returns `true` for control operations that mutate host state (creating virtual
    /// displays or transferring remote input focus), which MUST be rejected on view-only
    /// sessions.
    pub const fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::SidecarRequest(_) | Self::EnterEdge { .. } | Self::LeaveEdge { .. }
        )
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::SidecarRequest(spec) => spec.validate(),
            Self::SidecarAck {
                display_id,
                message,
                ..
            } => {
                if let Some(id) = display_id {
                    ensure!(
                        !id.trim().is_empty() && id.len() <= MAX_DISPLAY_ID_BYTES,
                        "Sidecar display_id must be 1..={MAX_DISPLAY_ID_BYTES} bytes."
                    );
                }
                if let Some(msg) = message {
                    ensure!(
                        msg.len() <= MAX_SIDECAR_MESSAGE_BYTES,
                        "Sidecar message exceeds {MAX_SIDECAR_MESSAGE_BYTES} bytes."
                    );
                }
                Ok(())
            }
            Self::EnterEdge { normalized_pos, .. } | Self::LeaveEdge { normalized_pos, .. } => {
                ensure!(
                    normalized_pos.is_finite() && (0.0..=1.0).contains(normalized_pos),
                    "Normalized edge position ({normalized_pos}) must be finite and within 0.0..=1.0."
                );
                Ok(())
            }
            Self::EdgePing | Self::EdgePong => Ok(()),
        }
    }

    pub fn encode_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).context("Failed to encode KVM control message.")?;
        ensure!(
            (1..=MAX_KVM_MSG_BYTES).contains(&bytes.len()),
            "KVM control message length ({}) exceeds {MAX_KVM_MSG_BYTES} bytes.",
            bytes.len()
        );
        Ok(bytes)
    }

    pub fn decode_json(bytes: &[u8]) -> Result<Self> {
        ensure!(
            (1..=MAX_KVM_MSG_BYTES).contains(&bytes.len()),
            "KVM control message length ({}) out of range (1..={MAX_KVM_MSG_BYTES}).",
            bytes.len()
        );
        let message: Self =
            serde_json::from_slice(bytes).context("Failed to decode KVM control message.")?;
        message.validate()?;
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_edge_opposite_is_involution() {
        assert_eq!(ScreenEdge::Left.opposite(), ScreenEdge::Right);
        assert_eq!(ScreenEdge::Right.opposite(), ScreenEdge::Left);
        assert_eq!(ScreenEdge::Top.opposite(), ScreenEdge::Bottom);
        assert_eq!(ScreenEdge::Bottom.opposite(), ScreenEdge::Top);
        for edge in ScreenEdge::ALL {
            assert_eq!(edge.opposite().opposite(), edge);
        }
        assert!(ScreenEdge::Left.is_horizontal());
        assert!(ScreenEdge::Right.is_horizontal());
        assert!(!ScreenEdge::Top.is_horizontal());
        assert!(!ScreenEdge::Bottom.is_horizontal());
    }

    #[test]
    fn sidecar_spec_validation_and_sanitization() {
        let spec = SidecarDisplaySpec {
            width: 2560,
            height: 1600,
            scale_factor_x100: 200,
            refresh_hz: 120,
            placement: ScreenEdge::Right,
        };
        assert!(spec.validate().is_ok());
        assert_eq!(spec.logical_width(), 1280);
        assert_eq!(spec.logical_height(), 800);

        let odd = SidecarDisplaySpec {
            width: 1921,
            ..spec
        };
        assert!(odd.validate().is_err());

        let bad_scale = SidecarDisplaySpec {
            scale_factor_x100: 25,
            ..spec
        };
        assert!(bad_scale.validate().is_err());

        let bad_hz = SidecarDisplaySpec {
            refresh_hz: 10,
            ..spec
        };
        assert!(bad_hz.validate().is_err());

        let sanitized =
            SidecarDisplaySpec::sanitized(2561, 1441, 500, 60, ScreenEdge::Left).unwrap();
        assert_eq!(sanitized.width % 2, 0);
        assert_eq!(sanitized.height % 2, 0);
        assert_eq!(sanitized.scale_factor_x100, MAX_SIDECAR_SCALE_FACTOR_X100);
    }

    #[test]
    fn kvm_control_message_json_roundtrip_and_bounds() {
        let messages = [
            KvmControlMessage::SidecarRequest(SidecarDisplaySpec {
                width: 1920,
                height: 1080,
                scale_factor_x100: 150,
                refresh_hz: 60,
                placement: ScreenEdge::Left,
            }),
            KvmControlMessage::SidecarAck {
                ok: true,
                display_id: Some("virtual-1".to_owned()),
                message: None,
            },
            KvmControlMessage::EnterEdge {
                entry_edge: ScreenEdge::Left,
                normalized_pos: 0.42,
            },
            KvmControlMessage::LeaveEdge {
                exit_edge: ScreenEdge::Right,
                normalized_pos: 0.75,
            },
            KvmControlMessage::EdgePing,
            KvmControlMessage::EdgePong,
        ];
        for msg in messages {
            let encoded = msg.encode_json().unwrap();
            let decoded = KvmControlMessage::decode_json(&encoded).unwrap();
            assert_eq!(decoded, msg);
        }

        // Invalid normalized_pos must fail validation
        let nan_enter = KvmControlMessage::EnterEdge {
            entry_edge: ScreenEdge::Left,
            normalized_pos: f32::NAN,
        };
        assert!(nan_enter.encode_json().is_err());

        let out_of_range = KvmControlMessage::LeaveEdge {
            exit_edge: ScreenEdge::Top,
            normalized_pos: 1.25,
        };
        assert!(out_of_range.encode_json().is_err());

        // Oversized payload must fail decoding
        let oversized = vec![b' '; MAX_KVM_MSG_BYTES + 1];
        assert!(KvmControlMessage::decode_json(&oversized).is_err());
        assert!(KvmControlMessage::decode_json(&[]).is_err());
    }

    #[test]
    fn kvm_topology_set_and_validate() {
        let mut topo = KvmTopology::default();
        assert!(!topo.edge_lock_enabled);
        assert!(topo.fullscreen_guard);
        assert!(!topo.has_enabled_peers());

        topo.set_edge(KvmPeerEdgeConfig {
            peer_id: "dev-mac".to_owned(),
            peer_label: "Studio Mac".to_owned(),
            peer_address: "198.51.100.14:47821".to_owned(),
            edge: ScreenEdge::Right,
            enabled: true,
        });
        assert!(topo.validate().is_ok());
        assert!(topo.has_enabled_peers());
        assert_eq!(
            topo.peer_for_edge(ScreenEdge::Right)
                .map(|p| p.peer_id.as_str()),
            Some("dev-mac")
        );

        // Reassigning the same peer to Left moves it cleanly without duplicates
        topo.set_edge(KvmPeerEdgeConfig {
            peer_id: "dev-mac".to_owned(),
            peer_label: "Studio Mac".to_owned(),
            peer_address: "198.51.100.14:47821".to_owned(),
            edge: ScreenEdge::Left,
            enabled: true,
        });
        assert!(topo.slot_for_edge(ScreenEdge::Right).is_none());
        assert_eq!(topo.edges.len(), 1);
        assert!(topo.validate().is_ok());
        assert!(topo.clear_edge(ScreenEdge::Left));
        assert!(!topo.clear_edge(ScreenEdge::Left));
    }

    #[test]
    fn mutating_classification_protects_view_only() {
        assert!(
            KvmControlMessage::SidecarRequest(SidecarDisplaySpec {
                width: 1920,
                height: 1080,
                scale_factor_x100: 100,
                refresh_hz: 60,
                placement: ScreenEdge::Right,
            })
            .is_mutating()
        );
        assert!(
            KvmControlMessage::EnterEdge {
                entry_edge: ScreenEdge::Left,
                normalized_pos: 0.5,
            }
            .is_mutating()
        );
        assert!(
            KvmControlMessage::LeaveEdge {
                exit_edge: ScreenEdge::Right,
                normalized_pos: 0.5,
            }
            .is_mutating()
        );
        assert!(
            !KvmControlMessage::SidecarAck {
                ok: true,
                display_id: None,
                message: None,
            }
            .is_mutating()
        );
        assert!(!KvmControlMessage::EdgePing.is_mutating());
        assert!(!KvmControlMessage::EdgePong.is_mutating());
    }
}
