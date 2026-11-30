//! Coherence Mode wire protocol types for seamless multi-window desktop fusion.
//!
//! Exchanged bidirectionally over QUIC auxiliary stream `AUX_COHERENCE = 12`
//! as length-prefixed UTF-8 JSON frames capped at [`MAX_COHERENCE_MSG_BYTES`].

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

/// Maximum serialized UTF-8 JSON size for any coherence wire message (256 KiB).
pub const MAX_COHERENCE_MSG_BYTES: usize = 256 * 1024;
/// Maximum number of windows included in a single [`CoherenceHostEvent::Snapshot`].
pub const MAX_COHERENCE_WINDOWS: usize = 256;
/// Maximum number of launchable apps included in a single [`CoherenceHostEvent::AppsList`].
pub const MAX_COHERENCE_APPS: usize = 512;
/// Maximum width or height accepted in window bounds (pixels).
pub const MAX_COHERENCE_DIMENSION: u32 = 32_768;

const MAX_TITLE_BYTES: usize = 512;
const MAX_APP_NAME_BYTES: usize = 256;
const MAX_APP_ID_BYTES: usize = 512;
const MAX_EXEC_HINT_BYTES: usize = 512;

/// Screen-space window rectangle relative to the active host display (top-left origin, pixels).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct CoherenceWindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl CoherenceWindowRect {
    /// Returns `true` when both dimensions are positive and within wire bounds.
    pub fn is_valid(&self) -> bool {
        (1..=MAX_COHERENCE_DIMENSION).contains(&self.width)
            && (1..=MAX_COHERENCE_DIMENSION).contains(&self.height)
    }

    /// Validates that dimensions are positive and within [`MAX_COHERENCE_DIMENSION`].
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.is_valid(),
            "Coherence window bounds {}x{} must be within 1..={MAX_COHERENCE_DIMENSION}.",
            self.width,
            self.height
        );
        Ok(())
    }

    /// Right edge (`x + width`) with saturating arithmetic.
    pub fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    /// Bottom edge (`y + height`) with saturating arithmetic.
    pub fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    /// Returns whether this rectangle overlaps a `(0, 0, screen_w, screen_h)` screen region.
    pub fn intersects_screen(&self, screen_width: u32, screen_height: u32) -> bool {
        if self.width == 0 || self.height == 0 || screen_width == 0 || screen_height == 0 {
            return false;
        }
        self.right() > 0
            && self.bottom() > 0
            && i64::from(self.x) < i64::from(screen_width)
            && i64::from(self.y) < i64::from(screen_height)
    }
}

/// Visual state of a remote top-level window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoherenceWindowState {
    #[default]
    Normal,
    Minimized,
    Maximized,
}

/// Descriptor for a single visible remote application window or owned popup.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoherenceWindowDescriptor {
    pub window_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<u64>,
    pub pid: u32,
    pub title: String,
    pub app_name: String,
    pub bounds: CoherenceWindowRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atlas_rect: Option<CoherenceWindowRect>,
    pub z_order: u32,
    pub state: CoherenceWindowState,
    pub is_popup: bool,
    pub is_focused: bool,
}

impl CoherenceWindowDescriptor {
    /// Truncates unbounded strings so serialized snapshots stay within wire budgets.
    pub fn sanitize(&mut self) {
        truncate_utf8_in_place(&mut self.title, MAX_TITLE_BYTES);
        truncate_utf8_in_place(&mut self.app_name, MAX_APP_NAME_BYTES);
        if self.bounds.width > MAX_COHERENCE_DIMENSION {
            self.bounds.width = MAX_COHERENCE_DIMENSION;
        }
        if self.bounds.height > MAX_COHERENCE_DIMENSION {
            self.bounds.height = MAX_COHERENCE_DIMENSION;
        }
        if let Some(atlas) = &mut self.atlas_rect {
            if atlas.width > MAX_COHERENCE_DIMENSION {
                atlas.width = MAX_COHERENCE_DIMENSION;
            }
            if atlas.height > MAX_COHERENCE_DIMENSION {
                atlas.height = MAX_COHERENCE_DIMENSION;
            }
        }
    }
}

/// Whitelisted launchable application advertised by the remote host.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoherenceAppEntry {
    pub id: String,
    pub name: String,
    pub exec_hint: String,
}

impl CoherenceAppEntry {
    /// Truncates string fields to safe wire bounds.
    pub fn sanitize(&mut self) {
        truncate_utf8_in_place(&mut self.id, MAX_APP_ID_BYTES);
        truncate_utf8_in_place(&mut self.name, MAX_APP_NAME_BYTES);
        truncate_utf8_in_place(&mut self.exec_hint, MAX_EXEC_HINT_BYTES);
    }
}

/// Host-to-viewer Coherence Mode events sent over `AUX_COHERENCE = 12`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoherenceHostEvent {
    Snapshot {
        generation: u64,
        screen_width: u32,
        screen_height: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        atlas_width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        atlas_height: Option<u32>,
        windows: Vec<CoherenceWindowDescriptor>,
    },
    AppsList {
        apps: Vec<CoherenceAppEntry>,
    },
    ModeChanged {
        enabled: bool,
    },
}

impl CoherenceHostEvent {
    /// Sanitizes list lengths and string fields in-place to enforce protocol limits.
    pub fn sanitize(&mut self) {
        match self {
            Self::Snapshot { windows, .. } => {
                if windows.len() > MAX_COHERENCE_WINDOWS {
                    windows.truncate(MAX_COHERENCE_WINDOWS);
                }
                for window in windows {
                    window.sanitize();
                }
            }
            Self::AppsList { apps } => {
                if apps.len() > MAX_COHERENCE_APPS {
                    apps.truncate(MAX_COHERENCE_APPS);
                }
                for app in apps {
                    app.sanitize();
                }
            }
            Self::ModeChanged { .. } => {}
        }
    }

    /// Serializes this event as UTF-8 JSON while strictly enforcing [`MAX_COHERENCE_MSG_BYTES`].
    /// Trailing windows/apps are trimmed if necessary so large desktops never break the stream.
    pub fn encode_json(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        if !bytes.is_empty() && bytes.len() <= MAX_COHERENCE_MSG_BYTES {
            if let Self::Snapshot { windows, .. } = self
                && windows.len() > MAX_COHERENCE_WINDOWS
            {
                // Fall through to sanitization path.
            } else if let Self::AppsList { apps } = self
                && apps.len() > MAX_COHERENCE_APPS
            {
                // Fall through to sanitization path.
            } else {
                return Ok(bytes);
            }
        }
        let mut trimmed = self.clone();
        trimmed.sanitize();
        loop {
            let encoded = serde_json::to_vec(&trimmed)?;
            if !encoded.is_empty() && encoded.len() <= MAX_COHERENCE_MSG_BYTES {
                return Ok(encoded);
            }
            match &mut trimmed {
                Self::Snapshot { windows, .. } if !windows.is_empty() => {
                    let next_len = windows.len() / 2;
                    windows.truncate(next_len);
                }
                Self::AppsList { apps } if !apps.is_empty() => {
                    let next_len = apps.len() / 2;
                    apps.truncate(next_len);
                }
                _ => {
                    bail!(
                        "Coherence host event exceeds wire size limit ({MAX_COHERENCE_MSG_BYTES} bytes)."
                    );
                }
            }
        }
    }

    /// Deserializes and validates a UTF-8 JSON [`CoherenceHostEvent`].
    pub fn decode_json(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_COHERENCE_MSG_BYTES,
            "Coherence host event payload size ({}) out of range (1..={MAX_COHERENCE_MSG_BYTES}).",
            bytes.len()
        );
        let event: Self = serde_json::from_slice(bytes)?;
        match &event {
            Self::Snapshot { windows, .. } => {
                ensure!(
                    windows.len() <= MAX_COHERENCE_WINDOWS,
                    "Coherence snapshot window count ({}) exceeds limit ({MAX_COHERENCE_WINDOWS}).",
                    windows.len()
                );
            }
            Self::AppsList { apps } => {
                ensure!(
                    apps.len() <= MAX_COHERENCE_APPS,
                    "Coherence apps list count ({}) exceeds limit ({MAX_COHERENCE_APPS}).",
                    apps.len()
                );
            }
            Self::ModeChanged { .. } => {}
        }
        Ok(event)
    }
}

/// Viewer-to-host Coherence Mode commands sent over `AUX_COHERENCE = 12`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoherenceViewerCommand {
    SetMode {
        enabled: bool,
    },
    FocusWindow {
        window_id: u64,
    },
    MoveResizeWindow {
        window_id: u64,
        bounds: CoherenceWindowRect,
    },
    SetWindowState {
        window_id: u64,
        state: CoherenceWindowState,
    },
    CloseWindow {
        window_id: u64,
    },
    ListApps,
    LaunchApp {
        app_id: String,
    },
}

impl CoherenceViewerCommand {
    /// Returns `true` for commands that mutate remote desktop window state or launch apps.
    /// View-only peers are strictly forbidden from sending mutating commands.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::FocusWindow { .. }
                | Self::MoveResizeWindow { .. }
                | Self::SetWindowState { .. }
                | Self::CloseWindow { .. }
                | Self::LaunchApp { .. }
        )
    }

    /// Validates command parameters before sending or executing.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::SetMode { .. } | Self::ListApps => Ok(()),
            Self::FocusWindow { window_id }
            | Self::SetWindowState { window_id, .. }
            | Self::CloseWindow { window_id } => {
                ensure!(*window_id != 0, "Coherence window_id cannot be zero.");
                Ok(())
            }
            Self::MoveResizeWindow { window_id, bounds } => {
                ensure!(*window_id != 0, "Coherence window_id cannot be zero.");
                bounds.validate()
            }
            Self::LaunchApp { app_id } => {
                ensure!(
                    !app_id.trim().is_empty(),
                    "Coherence LaunchApp app_id cannot be empty."
                );
                ensure!(
                    app_id.len() <= MAX_APP_ID_BYTES,
                    "Coherence LaunchApp app_id length ({}) exceeds limit ({MAX_APP_ID_BYTES}).",
                    app_id.len()
                );
                ensure!(
                    !app_id.contains('\0'),
                    "Coherence LaunchApp app_id cannot contain NUL bytes."
                );
                Ok(())
            }
        }
    }

    /// Serializes this command as UTF-8 JSON while enforcing [`MAX_COHERENCE_MSG_BYTES`].
    pub fn encode_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_COHERENCE_MSG_BYTES,
            "Coherence viewer command JSON size ({}) out of range.",
            bytes.len()
        );
        Ok(bytes)
    }

    /// Deserializes and validates a UTF-8 JSON [`CoherenceViewerCommand`].
    pub fn decode_json(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_COHERENCE_MSG_BYTES,
            "Coherence viewer command payload size ({}) out of range (1..={MAX_COHERENCE_MSG_BYTES}).",
            bytes.len()
        );
        let cmd: Self = serde_json::from_slice(bytes)?;
        cmd.validate()?;
        Ok(cmd)
    }
}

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
    fn coherence_host_event_roundtrip_and_size_caps() {
        let snapshot = CoherenceHostEvent::Snapshot {
            generation: 42,
            screen_width: 2560,
            screen_height: 1440,
            atlas_width: None,
            atlas_height: None,
            windows: vec![
                CoherenceWindowDescriptor {
                    window_id: 1001,
                    owner_id: None,
                    pid: 5120,
                    title: "main.rs — Visual Studio Code".into(),
                    app_name: "Code".into(),
                    bounds: CoherenceWindowRect {
                        x: 120,
                        y: 80,
                        width: 1280,
                        height: 820,
                    },
                    atlas_rect: None,
                    z_order: 0,
                    state: CoherenceWindowState::Normal,
                    is_popup: false,
                    is_focused: true,
                },
                CoherenceWindowDescriptor {
                    window_id: 1002,
                    owner_id: Some(1001),
                    pid: 5120,
                    title: "Save As".into(),
                    app_name: "Code".into(),
                    bounds: CoherenceWindowRect {
                        x: 340,
                        y: 220,
                        width: 640,
                        height: 440,
                    },
                    atlas_rect: None,
                    z_order: 1,
                    state: CoherenceWindowState::Normal,
                    is_popup: true,
                    is_focused: false,
                },
            ],
        };
        let encoded = snapshot.encode_json().expect("encode snapshot");
        let decoded = CoherenceHostEvent::decode_json(&encoded).expect("decode snapshot");
        assert_eq!(decoded, snapshot);

        let apps = CoherenceHostEvent::AppsList {
            apps: vec![CoherenceAppEntry {
                id: "app:vscode".into(),
                name: "Visual Studio Code".into(),
                exec_hint: "Code.exe".into(),
            }],
        };
        assert_eq!(
            CoherenceHostEvent::decode_json(&apps.encode_json().unwrap()).unwrap(),
            apps
        );

        let mode = CoherenceHostEvent::ModeChanged { enabled: true };
        assert_eq!(
            CoherenceHostEvent::decode_json(&mode.encode_json().unwrap()).unwrap(),
            mode
        );

        // Oversized snapshot trims trailing windows to fit MAX_COHERENCE_MSG_BYTES.
        let huge = CoherenceHostEvent::Snapshot {
            generation: 99,
            screen_width: 3840,
            screen_height: 2160,
            atlas_width: None,
            atlas_height: None,
            windows: (1..=600)
                .map(|i| CoherenceWindowDescriptor {
                    window_id: i,
                    owner_id: None,
                    pid: 42,
                    title: "W".repeat(1200),
                    app_name: "App".repeat(120),
                    bounds: CoherenceWindowRect {
                        x: 0,
                        y: 0,
                        width: 600,
                        height: 400,
                    },
                    atlas_rect: None,
                    z_order: i as u32,
                    state: CoherenceWindowState::Normal,
                    is_popup: false,
                    is_focused: false,
                })
                .collect(),
        };
        let encoded_huge = huge.encode_json().expect("trim oversized snapshot");
        assert!(encoded_huge.len() <= MAX_COHERENCE_MSG_BYTES);
        let decoded_huge = CoherenceHostEvent::decode_json(&encoded_huge).expect("decode trimmed");
        if let CoherenceHostEvent::Snapshot { windows, .. } = decoded_huge {
            assert!(windows.len() <= MAX_COHERENCE_WINDOWS);
        } else {
            panic!("expected Snapshot");
        }

        // Empty and > 256 KiB payloads are rejected on decode.
        assert!(CoherenceHostEvent::decode_json(b"").is_err());
        assert!(CoherenceHostEvent::decode_json(&vec![b' '; MAX_COHERENCE_MSG_BYTES + 1]).is_err());
    }

    #[test]
    fn coherence_viewer_command_validation_and_mutating_classification() {
        let non_mutating = [
            CoherenceViewerCommand::SetMode { enabled: true },
            CoherenceViewerCommand::SetMode { enabled: false },
            CoherenceViewerCommand::ListApps,
        ];
        for cmd in &non_mutating {
            assert!(!cmd.is_mutating(), "{cmd:?} should be non-mutating");
            let encoded = cmd.encode_json().expect("encode non-mutating");
            assert_eq!(CoherenceViewerCommand::decode_json(&encoded).unwrap(), *cmd);
        }

        let mutating = [
            CoherenceViewerCommand::FocusWindow { window_id: 7 },
            CoherenceViewerCommand::MoveResizeWindow {
                window_id: 7,
                bounds: CoherenceWindowRect {
                    x: -10,
                    y: 40,
                    width: 800,
                    height: 600,
                },
            },
            CoherenceViewerCommand::SetWindowState {
                window_id: 7,
                state: CoherenceWindowState::Maximized,
            },
            CoherenceViewerCommand::CloseWindow { window_id: 7 },
            CoherenceViewerCommand::LaunchApp {
                app_id: "/Applications/Terminal.app".into(),
            },
        ];
        for cmd in &mutating {
            assert!(cmd.is_mutating(), "{cmd:?} should be mutating");
            let encoded = cmd.encode_json().expect("encode mutating");
            assert_eq!(CoherenceViewerCommand::decode_json(&encoded).unwrap(), *cmd);
        }

        // Invalid commands rejected.
        assert!(
            CoherenceViewerCommand::FocusWindow { window_id: 0 }
                .encode_json()
                .is_err()
        );
        assert!(
            CoherenceViewerCommand::MoveResizeWindow {
                window_id: 1,
                bounds: CoherenceWindowRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 400,
                },
            }
            .encode_json()
            .is_err()
        );
        assert!(
            CoherenceViewerCommand::MoveResizeWindow {
                window_id: 1,
                bounds: CoherenceWindowRect {
                    x: 0,
                    y: 0,
                    width: MAX_COHERENCE_DIMENSION + 1,
                    height: 400,
                },
            }
            .encode_json()
            .is_err()
        );
        assert!(
            CoherenceViewerCommand::LaunchApp {
                app_id: "   ".into(),
            }
            .encode_json()
            .is_err()
        );
        assert!(
            CoherenceViewerCommand::LaunchApp {
                app_id: "bad\0app".into(),
            }
            .encode_json()
            .is_err()
        );
        assert!(CoherenceViewerCommand::decode_json(b"").is_err());
        assert!(
            CoherenceViewerCommand::decode_json(&vec![b' '; MAX_COHERENCE_MSG_BYTES + 1]).is_err()
        );
    }

    #[test]
    fn coherence_window_rect_intersection() {
        let on_screen = CoherenceWindowRect {
            x: -50,
            y: 100,
            width: 400,
            height: 300,
        };
        assert!(on_screen.intersects_screen(1920, 1080));

        let off_left = CoherenceWindowRect {
            x: -500,
            y: 100,
            width: 400,
            height: 300,
        };
        assert!(!off_left.intersects_screen(1920, 1080));

        let off_right = CoherenceWindowRect {
            x: 1920,
            y: 100,
            width: 400,
            height: 300,
        };
        assert!(!off_right.intersects_screen(1920, 1080));
    }

    #[test]
    fn coherence_atlas_wire_backwards_compat_and_roundtrip() {
        // Legacy Snapshot JSON without atlas_width / atlas_height / atlas_rect must decode cleanly.
        let legacy_json = r#"{
            "type": "snapshot",
            "generation": 7,
            "screen_width": 2560,
            "screen_height": 1440,
            "windows": [{
                "window_id": 500,
                "pid": 1234,
                "title": "Notepad",
                "app_name": "notepad",
                "bounds": {"x": 100, "y": 80, "width": 800, "height": 600},
                "z_order": 0,
                "state": "normal",
                "is_popup": false,
                "is_focused": true
            }]
        }"#;
        let decoded_legacy =
            CoherenceHostEvent::decode_json(legacy_json.as_bytes()).expect("decode legacy");
        match &decoded_legacy {
            CoherenceHostEvent::Snapshot {
                generation,
                screen_width,
                screen_height,
                atlas_width,
                atlas_height,
                windows,
            } => {
                assert_eq!(*generation, 7);
                assert_eq!((*screen_width, *screen_height), (2560, 1440));
                assert_eq!(*atlas_width, None);
                assert_eq!(*atlas_height, None);
                assert_eq!(windows.len(), 1);
                assert_eq!(windows[0].atlas_rect, None);
            }
            other => panic!("expected Snapshot, got {other:?}"),
        }

        // Re-encoding when Atlas fields are None must omit them completely from JSON.
        let reencoded = decoded_legacy.encode_json().expect("re-encode legacy");
        let reencoded_str = std::str::from_utf8(&reencoded).expect("utf8");
        assert!(!reencoded_str.contains("atlas_width"));
        assert!(!reencoded_str.contains("atlas_height"));
        assert!(!reencoded_str.contains("atlas_rect"));

        // Atlas-enabled Snapshot carries exact field names and roundtrips faithfully.
        let atlas_snapshot = CoherenceHostEvent::Snapshot {
            generation: 8,
            screen_width: 2560,
            screen_height: 1440,
            atlas_width: Some(2560),
            atlas_height: Some(1440),
            windows: vec![
                CoherenceWindowDescriptor {
                    window_id: 500,
                    owner_id: None,
                    pid: 1234,
                    title: "Notepad".into(),
                    app_name: "notepad".into(),
                    bounds: CoherenceWindowRect {
                        x: 100,
                        y: 80,
                        width: 800,
                        height: 600,
                    },
                    atlas_rect: Some(CoherenceWindowRect {
                        x: 0,
                        y: 0,
                        width: 1200,
                        height: 900,
                    }),
                    z_order: 0,
                    state: CoherenceWindowState::Normal,
                    is_popup: false,
                    is_focused: true,
                },
                CoherenceWindowDescriptor {
                    window_id: 501,
                    owner_id: None,
                    pid: 5678,
                    title: "Minimized App".into(),
                    app_name: "calc".into(),
                    bounds: CoherenceWindowRect {
                        x: 0,
                        y: 0,
                        width: 400,
                        height: 300,
                    },
                    atlas_rect: None,
                    z_order: 1,
                    state: CoherenceWindowState::Minimized,
                    is_popup: false,
                    is_focused: false,
                },
            ],
        };
        let encoded = atlas_snapshot.encode_json().expect("encode atlas snapshot");
        let value: serde_json::Value = serde_json::from_slice(&encoded).expect("json value");
        assert_eq!(value["atlas_width"], 2560);
        assert_eq!(value["atlas_height"], 1440);
        assert_eq!(value["windows"][0]["atlas_rect"]["x"], 0);
        assert_eq!(value["windows"][0]["atlas_rect"]["y"], 0);
        assert_eq!(value["windows"][0]["atlas_rect"]["width"], 1200);
        assert_eq!(value["windows"][0]["atlas_rect"]["height"], 900);
        assert!(value["windows"][1].get("atlas_rect").is_none());

        let roundtripped =
            CoherenceHostEvent::decode_json(&encoded).expect("decode atlas snapshot");
        assert_eq!(roundtripped, atlas_snapshot);
    }
}
