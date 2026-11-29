//! Chunked file upload receiver over the WebRTC `"remoters-control"` DataChannel.
//!
//! Protocol (JSON text messages on `"remoters-control"`):
//! - Client -> Host:
//!   - `{"type":"file_start","id":"<id>","name":"<relative_name>","size":<bytes>}`
//!   - `{"type":"file_chunk","id":"<id>","data":"<base64>"}`
//!   - `{"type":"file_end","id":"<id>"}`
//!   - `{"type":"file_cancel","id":"<id>"}`
//! - Host -> Client:
//!   - `{"type":"file_ack","id":"<id>","ok":true,"saved_path":"<path>"}`
//!   - `{"type":"file_ack","id":"<id>","ok":false,"error":"<reason>"}`

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::Serialize;

use crate::session::{ReceivedFile, sanitize_relative_path, unique_destination};

/// Maximum single file size accepted over the WebRTC browser DataChannel (64 MiB).
pub const MAX_WEB_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum decoded payload accepted in a single `file_chunk` message (256 KiB).
const MAX_WEB_FILE_CHUNK_BYTES: usize = 256 * 1024;
/// Maximum UTF-8 byte length of a transfer ID.
const MAX_TRANSFER_ID_BYTES: usize = 64;
/// Maximum concurrent in-flight browser uploads per WebRTC session.
const MAX_ACTIVE_WEB_TRANSFERS: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct OutgoingFileAck {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) id: String,
    pub(crate) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) saved_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

impl OutgoingFileAck {
    pub(crate) fn ok(id: String, saved_path: String) -> Self {
        Self {
            kind: "file_ack",
            id,
            ok: true,
            saved_path: Some(saved_path),
            error: None,
        }
    }

    pub(crate) fn err(id: String, error: impl Into<String>) -> Self {
        Self {
            kind: "file_ack",
            id,
            ok: false,
            saved_path: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct FileControlOutcome {
    pub(crate) ack: Option<OutgoingFileAck>,
    pub(crate) completed: Option<ReceivedFile>,
}

struct ActiveTransfer {
    relative_path: String,
    dest_path: PathBuf,
    file: File,
    declared_size: u64,
    received_bytes: u64,
}

impl ActiveTransfer {
    fn abort_and_remove(self) {
        let path = self.dest_path;
        drop(self.file);
        let _ = std::fs::remove_file(path);
    }
}

/// Resolves the host's default receive directory for WebRTC browser uploads
/// (`~/Downloads`, falling back to `~/Desktop` or temp dir).
pub(crate) fn default_web_receive_dir() -> PathBuf {
    if let Some(downloads) = dirs::download_dir().filter(|p| p.is_dir()) {
        return downloads;
    }
    if let Some(home) = dirs::home_dir() {
        let downloads = home.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        let desktop = home.join("Desktop");
        if desktop.is_dir() {
            return desktop;
        }
    }
    if let Some(desktop) = dirs::desktop_dir().filter(|p| p.is_dir()) {
        return desktop;
    }
    std::env::temp_dir().join("Remoters")
}

/// Safely creates a unique file inside `root` for `relative`, verifying that no parent
/// segment traverses a symbolic link and that the canonical parent stays within `root`.
fn create_safe_web_destination(root: &Path, relative: &Path) -> Result<(PathBuf, File)> {
    std::fs::create_dir_all(root)?;
    let canon_root = std::fs::canonicalize(root)?;
    let components: Vec<_> = relative.components().collect();
    ensure!(
        !components.is_empty() && components.iter().all(|c| matches!(c, Component::Normal(_))),
        "Invalid relative destination path."
    );

    let mut current = root.to_path_buf();
    for dir_comp in &components[..components.len() - 1] {
        current.push(dir_comp);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "Destination path traverses a symbolic link."
                );
                ensure!(meta.is_dir(), "Destination parent is not a directory.");
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)?;
            }
            Err(err) => return Err(err.into()),
        }
    }

    let canon_parent = std::fs::canonicalize(&current)?;
    ensure!(
        canon_parent.starts_with(&canon_root),
        "Destination path escapes receive directory."
    );

    let dest = unique_destination(root, relative)?;
    ensure!(
        dest.parent().is_some_and(|p| p == current),
        "Destination parent mismatch."
    );
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)?;
    Ok((dest, file))
}

fn validate_transfer_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= MAX_TRANSFER_ID_BYTES,
        "Invalid file transfer ID."
    );
    Ok(())
}

/// Stateful per-connection receiver for chunked browser-to-host file transfers.
/// Automatically deletes any incomplete files on drop.
pub(crate) struct WebFileReceiver {
    can_control: bool,
    receive_dir: Option<PathBuf>,
    active: HashMap<String, ActiveTransfer>,
}

impl WebFileReceiver {
    pub(crate) fn new(can_control: bool, receive_dir: Option<PathBuf>) -> Self {
        Self {
            can_control,
            receive_dir,
            active: HashMap::new(),
        }
    }

    pub(crate) fn handle_start(
        &mut self,
        id: String,
        name: String,
        size: u64,
    ) -> FileControlOutcome {
        if let Err(err) = validate_transfer_id(&id) {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(id, err.to_string())),
                completed: None,
            };
        }
        if !self.can_control {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    "File transfer is disabled in view-only sessions.",
                )),
                completed: None,
            };
        }
        let Some(root) = self.receive_dir.as_ref() else {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    "File transfer receive directory is not configured.",
                )),
                completed: None,
            };
        };
        if size > MAX_WEB_FILE_BYTES {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    format!(
                        "File exceeds maximum allowed size of {} MiB.",
                        MAX_WEB_FILE_BYTES / (1024 * 1024)
                    ),
                )),
                completed: None,
            };
        }
        if self.active.contains_key(&id) {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(id, "Transfer ID is already active.")),
                completed: None,
            };
        }
        if self.active.len() >= MAX_ACTIVE_WEB_TRANSFERS {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    "Too many concurrent file transfers.",
                )),
                completed: None,
            };
        }

        let sanitized = match sanitize_relative_path(&name) {
            Ok(rel) => rel,
            Err(err) => {
                return FileControlOutcome {
                    ack: Some(OutgoingFileAck::err(id, err.to_string())),
                    completed: None,
                };
            }
        };

        let (dest_path, file) = match create_safe_web_destination(root, &sanitized) {
            Ok(created) => created,
            Err(err) => {
                return FileControlOutcome {
                    ack: Some(OutgoingFileAck::err(id, err.to_string())),
                    completed: None,
                };
            }
        };

        let relative_path = sanitized.to_string_lossy().replace('\\', "/");
        self.active.insert(
            id,
            ActiveTransfer {
                relative_path,
                dest_path,
                file,
                declared_size: size,
                received_bytes: 0,
            },
        );
        FileControlOutcome::default()
    }

    pub(crate) fn handle_chunk(&mut self, id: String, data_b64: String) -> FileControlOutcome {
        if !self.can_control {
            return FileControlOutcome::default();
        }
        let Some(mut transfer) = self.active.remove(&id) else {
            return FileControlOutcome::default();
        };

        match decode_and_write_chunk(&mut transfer, &data_b64) {
            Ok(()) => {
                self.active.insert(id, transfer);
                FileControlOutcome::default()
            }
            Err(err) => {
                transfer.abort_and_remove();
                FileControlOutcome {
                    ack: Some(OutgoingFileAck::err(id, err.to_string())),
                    completed: None,
                }
            }
        }
    }

    pub(crate) fn handle_end(&mut self, id: String) -> FileControlOutcome {
        if !self.can_control {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    "File transfer is disabled in view-only sessions.",
                )),
                completed: None,
            };
        }
        let Some(mut transfer) = self.active.remove(&id) else {
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    "Unknown or already aborted transfer.",
                )),
                completed: None,
            };
        };

        if transfer.received_bytes != transfer.declared_size {
            let received = transfer.received_bytes;
            let expected = transfer.declared_size;
            transfer.abort_and_remove();
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    format!("Incomplete file transfer ({received} of {expected} bytes received)."),
                )),
                completed: None,
            };
        }

        if let Err(err) = transfer.file.flush() {
            transfer.abort_and_remove();
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(
                    id,
                    format!("Failed to flush received file: {err}"),
                )),
                completed: None,
            };
        }

        let saved_display = transfer.dest_path.to_string_lossy().into_owned();
        let received = ReceivedFile {
            relative_path: transfer.relative_path,
            saved_path: transfer.dest_path,
            bytes: transfer.received_bytes,
        };
        FileControlOutcome {
            ack: Some(OutgoingFileAck::ok(id, saved_display)),
            completed: Some(received),
        }
    }

    pub(crate) fn handle_cancel(&mut self, id: String) -> FileControlOutcome {
        if let Some(transfer) = self.active.remove(&id) {
            transfer.abort_and_remove();
            return FileControlOutcome {
                ack: Some(OutgoingFileAck::err(id, "Transfer cancelled.")),
                completed: None,
            };
        }
        FileControlOutcome::default()
    }

    pub(crate) fn abort_all(&mut self) {
        for (_, transfer) in self.active.drain() {
            transfer.abort_and_remove();
        }
    }
}

impl Drop for WebFileReceiver {
    fn drop(&mut self) {
        self.abort_all();
    }
}

fn decode_and_write_chunk(transfer: &mut ActiveTransfer, data_b64: &str) -> Result<()> {
    // Base64 expands 3 bytes into 4 chars; bound encoded length before allocating.
    let max_b64_len = (MAX_WEB_FILE_CHUNK_BYTES / 3 + 2) * 4;
    ensure!(
        data_b64.len() <= max_b64_len,
        "File chunk exceeds maximum chunk size."
    );
    let decoded = BASE64_STANDARD
        .decode(data_b64)
        .map_err(|e| anyhow::anyhow!("Invalid base64 chunk: {e}"))?;
    ensure!(
        decoded.len() <= MAX_WEB_FILE_CHUNK_BYTES,
        "File chunk exceeds maximum chunk size."
    );
    let next_total = transfer
        .received_bytes
        .checked_add(decoded.len() as u64)
        .ok_or_else(|| anyhow::anyhow!("File size overflow."))?;
    if next_total > MAX_WEB_FILE_BYTES {
        bail!(
            "File exceeds maximum allowed size of {} MiB.",
            MAX_WEB_FILE_BYTES / (1024 * 1024)
        );
    }
    if next_total > transfer.declared_size {
        bail!("Received more bytes than declared in file_start.");
    }
    transfer.file.write_all(&decoded)?;
    transfer.received_bytes = next_total;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

    use super::{MAX_WEB_FILE_BYTES, WebFileReceiver};

    fn temp_receive_dir(label: &str) -> PathBuf {
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).expect("fill nonce");
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("remoters-webrtc-ft-{label}-{hex}"));
        std::fs::create_dir_all(&dir).expect("create temp receive dir");
        dir
    }

    #[test]
    fn chunk_reassembly_writes_complete_file_and_deduplicates_names() {
        let dir = temp_receive_dir("reassembly");
        let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));

        let payload: Vec<u8> = (0..40_000).map(|i| (i % 251) as u8).collect();
        let start = receiver.handle_start("tx-1".into(), "report.bin".into(), payload.len() as u64);
        assert!(start.ack.is_none());
        assert!(start.completed.is_none());

        for chunk in payload.chunks(16_384) {
            let res = receiver.handle_chunk("tx-1".into(), BASE64_STANDARD.encode(chunk));
            assert!(res.ack.is_none());
            assert!(res.completed.is_none());
        }

        let end = receiver.handle_end("tx-1".into());
        let ack = end.ack.expect("expected completion ack");
        assert!(ack.ok, "expected ok ack, got {ack:?}");
        let file = end.completed.expect("expected ReceivedFile");
        assert_eq!(file.relative_path, "report.bin");
        assert_eq!(file.saved_path, dir.join("report.bin"));
        assert_eq!(file.bytes, payload.len() as u64);
        assert_eq!(std::fs::read(&file.saved_path).unwrap(), payload);

        // Sending a second file with the same name must deduplicate without overwriting.
        let second_payload = b"second copy";
        assert!(
            receiver
                .handle_start(
                    "tx-2".into(),
                    "report.bin".into(),
                    second_payload.len() as u64
                )
                .ack
                .is_none()
        );
        assert!(
            receiver
                .handle_chunk("tx-2".into(), BASE64_STANDARD.encode(second_payload))
                .ack
                .is_none()
        );
        let end2 = receiver.handle_end("tx-2".into());
        let file2 = end2.completed.expect("second ReceivedFile");
        assert_eq!(file2.saved_path, dir.join("report (1).bin"));
        assert_eq!(std::fs::read(&file2.saved_path).unwrap(), second_payload);
        assert_eq!(std::fs::read(&file.saved_path).unwrap(), payload);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancellation_removes_partial_file_and_acks() {
        let dir = temp_receive_dir("cancel");
        let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));

        assert!(
            receiver
                .handle_start("tx-cancel".into(), "partial.dat".into(), 1024)
                .ack
                .is_none()
        );
        assert!(
            receiver
                .handle_chunk("tx-cancel".into(), BASE64_STANDARD.encode(b"partial-bytes"))
                .ack
                .is_none()
        );
        assert!(dir.join("partial.dat").exists());

        let cancel = receiver.handle_cancel("tx-cancel".into());
        let ack = cancel.ack.expect("expected cancel ack");
        assert!(!ack.ok);
        assert!(cancel.completed.is_none());
        assert!(
            !dir.join("partial.dat").exists(),
            "partial file must be deleted on cancel"
        );

        // Subsequent end on cancelled transfer must fail cleanly.
        let late_end = receiver.handle_end("tx-cancel".into());
        assert!(!late_end.ack.expect("late end ack").ok);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_cleans_up_incomplete_transfer() {
        let dir = temp_receive_dir("drop");
        {
            let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));
            assert!(
                receiver
                    .handle_start("tx-drop".into(), "orphan.bin".into(), 500)
                    .ack
                    .is_none()
            );
            assert!(
                receiver
                    .handle_chunk("tx-drop".into(), BASE64_STANDARD.encode(b"half"))
                    .ack
                    .is_none()
            );
            assert!(dir.join("orphan.bin").exists());
        }
        assert!(
            !dir.join("orphan.bin").exists(),
            "partial file must be removed when WebFileReceiver drops"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abort_all_removes_active_partial_files_on_channel_close() {
        let dir = temp_receive_dir("abort-all");
        let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));

        assert!(
            receiver
                .handle_start("tx-a".into(), "first.bin".into(), 100)
                .ack
                .is_none()
        );
        assert!(
            receiver
                .handle_chunk("tx-a".into(), BASE64_STANDARD.encode(b"part1"))
                .ack
                .is_none()
        );
        assert!(
            receiver
                .handle_start("tx-b".into(), "second.bin".into(), 200)
                .ack
                .is_none()
        );
        assert!(dir.join("first.bin").exists());
        assert!(dir.join("second.bin").exists());

        receiver.abort_all();

        assert!(!dir.join("first.bin").exists());
        assert!(!dir.join("second.bin").exists());
        assert!(!receiver.handle_end("tx-a".into()).ack.unwrap().ok);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_only_sessions_reject_file_transfer() {
        let dir = temp_receive_dir("viewonly");
        let mut receiver = WebFileReceiver::new(false, Some(dir.clone()));

        let start = receiver.handle_start("tx-vo".into(), "secret.txt".into(), 5);
        let ack = start.ack.expect("view-only rejection ack");
        assert!(!ack.ok);
        assert!(
            ack.error
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("view-only")
        );
        assert!(start.completed.is_none());
        assert!(!dir.join("secret.txt").exists());

        let end = receiver.handle_end("tx-vo".into());
        assert!(!end.ack.expect("end rejection ack").ok);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_files_are_rejected_at_start_and_chunk_boundaries() {
        let dir = temp_receive_dir("oversized");
        let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));

        // Declared size > MAX_WEB_FILE_BYTES rejected immediately at start.
        let start =
            receiver.handle_start("tx-big".into(), "huge.iso".into(), MAX_WEB_FILE_BYTES + 1);
        let ack = start.ack.expect("oversized start ack");
        assert!(!ack.ok);
        assert!(!dir.join("huge.iso").exists());

        // Sneaky client declaring small size but sending extra bytes in chunk is rejected and cleaned up.
        assert!(
            receiver
                .handle_start("tx-overflow".into(), "sneaky.bin".into(), 4)
                .ack
                .is_none()
        );
        let overflow =
            receiver.handle_chunk("tx-overflow".into(), BASE64_STANDARD.encode(b"0123456789"));
        let overflow_ack = overflow.ack.expect("overflow rejection ack");
        assert!(!overflow_ack.ok);
        assert!(
            !dir.join("sneaky.bin").exists(),
            "overflowed partial file must be removed"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_and_unsafe_paths_are_rejected() {
        let dir = temp_receive_dir("traversal");
        let mut receiver = WebFileReceiver::new(true, Some(dir.clone()));

        for (idx, bad_name) in [
            "../escape.txt",
            "a/../../escape.txt",
            "/etc/passwd",
            "\\Windows\\System32\\evil.dll",
            "bad\0name.txt",
            "bad:name.txt",
            "",
        ]
        .iter()
        .enumerate()
        {
            let res = receiver.handle_start(format!("tx-bad-{idx}"), (*bad_name).into(), 10);
            let ack = res.ack.expect("bad path must be rejected");
            assert!(!ack.ok, "expected rejection for {bad_name:?}");
            assert!(res.completed.is_none());
        }

        #[cfg(unix)]
        {
            let outside = temp_receive_dir("outside");
            let link_path = dir.join("escape_link");
            std::os::unix::fs::symlink(&outside, &link_path).expect("create symlink");

            let res = receiver.handle_start("tx-symlink".into(), "escape_link/pwn.txt".into(), 4);
            let ack = res.ack.expect("symlink traversal must be rejected");
            assert!(!ack.ok);
            assert!(!outside.join("pwn.txt").exists());

            let _ = std::fs::remove_dir_all(&outside);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
