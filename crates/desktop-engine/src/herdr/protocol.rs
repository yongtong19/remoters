//! Wire protocol types, framed header codec, and state-transition helpers for `herdr-core`.

use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub const FRAME_HEADER_BYTES: usize = 9;
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

pub const FRAME_DATA: u8 = 0;
pub const FRAME_CREDIT: u8 = 1;
pub const FRAME_CLOSE: u8 = 2;
pub const FRAME_RESIZE: u8 = 3;
pub const FRAME_FOCUS: u8 = 4;
pub const FRAME_FACTS: u8 = 5;
pub const FRAME_AUTOMATIC_INPUT: u8 = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameHeader {
    pub channel: u32,
    pub kind: u8,
    pub len: u32,
}

pub fn encode_frame_header(channel: u32, kind: u8, len: u32) -> [u8; FRAME_HEADER_BYTES] {
    let mut out = [0u8; FRAME_HEADER_BYTES];
    out[0..4].copy_from_slice(&channel.to_le_bytes());
    out[4] = kind;
    out[5..9].copy_from_slice(&len.to_le_bytes());
    out
}

pub fn encode_frame(channel: u32, kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        payload.len() <= MAX_FRAME_PAYLOAD_BYTES,
        "herdr frame payload ({} bytes) exceeds 16 MiB limit.",
        payload.len()
    );
    ensure!(
        kind <= FRAME_AUTOMATIC_INPUT,
        "Unknown herdr frame kind: {kind}"
    );
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(&encode_frame_header(channel, kind, payload.len() as u32));
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn decode_frame_header(buf: &[u8; FRAME_HEADER_BYTES]) -> Result<FrameHeader> {
    let channel = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let kind = buf[4];
    let len = u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]);
    ensure!(
        kind <= FRAME_AUTOMATIC_INPUT,
        "Unknown herdr frame kind: {kind}"
    );
    if (len as usize) > MAX_FRAME_PAYLOAD_BYTES {
        bail!("herdr frame payload ({len} bytes) exceeds 16 MiB limit.");
    }
    Ok(FrameHeader { channel, kind, len })
}

pub fn encode_credit_payload(bytes_consumed: u32) -> [u8; 4] {
    bytes_consumed.to_le_bytes()
}

pub fn encode_resize_payload(cols: u16, rows: u16) -> [u8; 4] {
    let mut out = [0u8; 4];
    out[0..2].copy_from_slice(&cols.to_le_bytes());
    out[2..4].copy_from_slice(&rows.to_le_bytes());
    out
}

pub fn encode_focus_payload(focused: bool) -> [u8; 1] {
    [u8::from(focused)]
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrStatus {
    pub state: String,
    pub kind: Option<String>,
    pub msg: Option<String>,
    pub title: Option<String>,
    pub app: Option<String>,
    pub progress: Option<u8>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrForeground {
    pub pid: i32,
    pub name: String,
    pub argv: Vec<String>,
    pub cwd: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrTerminal {
    pub address: String,
    pub name: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub state: String,
    pub status: Option<HerdrStatus>,
    pub status_ms: Option<u64>,
    pub title: String,
    pub cols: u16,
    pub rows: u16,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub template: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub foreground: Option<HerdrForeground>,
    pub pid: Option<u32>,
    pub keep: bool,
    pub reason: Option<String>,
    pub turn: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HerdrTemplate {
    pub name: String,
    pub description: String,
    pub command: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentMachineSnapshot {
    pub machine_id: String,
    pub display_name: String,
    pub is_local: bool,
    pub connection_state: String,
    pub hc_version: Option<String>,
    pub error: Option<String>,
    pub terminals: Vec<HerdrTerminal>,
    pub templates: Vec<HerdrTemplate>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentNotificationPayload {
    pub machine_id: String,
    pub display_name: String,
    pub terminal_address: String,
    pub terminal_title: String,
    pub state: String,
    pub kind: Option<String>,
    pub msg: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentAttachStatePayload {
    pub attach_id: u64,
    pub machine_id: String,
    pub terminal_address: String,
    pub state: String,
    pub cols: u16,
    pub rows: u16,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentFilePutResultPayload {
    pub request_id: u64,
    pub machine_id: String,
    pub terminal_address: String,
    pub path: Option<String>,
    pub bytes: Option<u64>,
    pub error: Option<String>,
}

/// Emits `(state, kind, msg)` ONLY when a terminal newly transitions into `"blocked"` or `"done"`
/// so unchanged status updates or repeated snapshots never spam notifications.
pub fn detect_status_notification<'a>(
    prev: Option<&HerdrTerminal>,
    next: &'a HerdrTerminal,
) -> Option<(&'a str, Option<&'a str>, Option<&'a str>)> {
    if next.state == "finished" {
        return None;
    }
    let next_status = next.status.as_ref()?;
    let state = next_status.state.as_str();
    if !matches!(state, "blocked" | "done") {
        return None;
    }
    if let Some(prev_term) = prev
        && prev_term.state != "finished"
        && let Some(prev_status) = prev_term.status.as_ref()
        && prev_status.state == state
        && prev_status.kind == next_status.kind
        && prev_status.msg == next_status.msg
    {
        return None;
    }
    Some((
        state,
        next_status.kind.as_deref(),
        next_status.msg.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        FRAME_AUTOMATIC_INPUT, FRAME_CREDIT, FRAME_DATA, FRAME_HEADER_BYTES, FRAME_RESIZE,
        HerdrStatus, HerdrTerminal, MAX_FRAME_PAYLOAD_BYTES, decode_frame_header,
        detect_status_notification, encode_credit_payload, encode_focus_payload, encode_frame,
        encode_resize_payload,
    };

    #[test]
    fn frame_codec_roundtrip_and_limits() {
        let data = encode_frame(7, FRAME_DATA, b"hello").unwrap();
        assert_eq!(data.len(), FRAME_HEADER_BYTES + 5);
        let hdr = decode_frame_header(&data[..FRAME_HEADER_BYTES].try_into().unwrap()).unwrap();
        assert_eq!(hdr.channel, 7);
        assert_eq!(hdr.kind, FRAME_DATA);
        assert_eq!(hdr.len, 5);
        assert_eq!(&data[FRAME_HEADER_BYTES..], b"hello");

        let credit = encode_frame(3, FRAME_CREDIT, &encode_credit_payload(4096)).unwrap();
        let credit_hdr =
            decode_frame_header(&credit[..FRAME_HEADER_BYTES].try_into().unwrap()).unwrap();
        assert_eq!(credit_hdr.channel, 3);
        assert_eq!(credit_hdr.kind, FRAME_CREDIT);
        assert_eq!(
            u32::from_le_bytes(credit[FRAME_HEADER_BYTES..].try_into().unwrap()),
            4096
        );

        let resize = encode_frame(3, FRAME_RESIZE, &encode_resize_payload(120, 40)).unwrap();
        assert_eq!(resize[FRAME_HEADER_BYTES..], [120, 0, 40, 0]);
        assert_eq!(encode_focus_payload(true), [1]);
        assert_eq!(encode_focus_payload(false), [0]);

        let oversized = vec![0u8; MAX_FRAME_PAYLOAD_BYTES + 1];
        assert!(encode_frame(0, FRAME_AUTOMATIC_INPUT, &oversized).is_err());

        let mut bad_hdr = [0u8; FRAME_HEADER_BYTES];
        bad_hdr[4] = 99;
        assert!(decode_frame_header(&bad_hdr).is_err());
    }

    #[test]
    fn status_notification_fires_only_on_blocked_or_done_transitions() {
        let mut t = HerdrTerminal {
            address: "t1".into(),
            state: "live".into(),
            status: Some(HerdrStatus {
                state: "working".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(detect_status_notification(None, &t).is_none());

        let mut blocked = t.clone();
        blocked.status = Some(HerdrStatus {
            state: "blocked".into(),
            kind: Some("permission".into()),
            msg: Some("Allow command?".into()),
            ..Default::default()
        });
        assert_eq!(
            detect_status_notification(Some(&t), &blocked),
            Some(("blocked", Some("permission"), Some("Allow command?")))
        );
        // Same blocked status again should not re-notify.
        assert!(detect_status_notification(Some(&blocked), &blocked).is_none());

        // Transition into done notifies.
        let mut done = blocked.clone();
        done.status = Some(HerdrStatus {
            state: "done".into(),
            msg: Some("Finished task".into()),
            ..Default::default()
        });
        assert_eq!(
            detect_status_notification(Some(&blocked), &done),
            Some(("done", None, Some("Finished task")))
        );

        // Finished terminal never notifies even if status field lingers.
        t.state = "finished".into();
        t.status = done.status.clone();
        assert!(detect_status_notification(None, &t).is_none());
    }
}
