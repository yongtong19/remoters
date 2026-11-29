use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use gpui::{App, Context};
use remoters_core::session::{
    MAX_CLIPBOARD_FILES_COUNT, MAX_CLIPBOARD_FILES_TOTAL_BYTES, MAX_DROP_FILES_COUNT,
    MAX_FILE_TRANSFER_BYTES,
};

use crate::{
    clipboard::{self, ClipboardPoll, LocalClipboard},
    i18n,
};

use super::state::{Desktop, LargeClipboardPrompt};

fn inspect_large_clipboard_dir(
    dir: &Path,
    count: &mut usize,
    total_bytes: &mut u64,
    depth: usize,
) -> bool {
    if depth > 12 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            let len = meta.len();
            if len > MAX_FILE_TRANSFER_BYTES {
                return false;
            }
            *count += 1;
            if *count > MAX_DROP_FILES_COUNT {
                return false;
            }
            *total_bytes = total_bytes.saturating_add(len);
        } else if meta.is_dir()
            && !inspect_large_clipboard_dir(&path, count, total_bytes, depth + 1)
        {
            return false;
        }
    }
    true
}

/// Inspects OS clipboard file paths that were skipped by automatic clipboard sync.
/// Returns `Some((file_count, total_bytes))` when regular files exist that exceeded
/// the 64 MiB / auto-sync clipboard threshold while still remaining sendable as a drop batch.
pub(crate) fn inspect_large_clipboard_paths(paths: &[PathBuf]) -> Option<(usize, u64)> {
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            let len = meta.len();
            if len > MAX_FILE_TRANSFER_BYTES {
                return None;
            }
            count += 1;
            if count > MAX_DROP_FILES_COUNT {
                return None;
            }
            total_bytes = total_bytes.saturating_add(len);
        } else if meta.is_dir()
            && !inspect_large_clipboard_dir(path, &mut count, &mut total_bytes, 0)
        {
            return None;
        }
    }
    if count > 0
        && (total_bytes > MAX_CLIPBOARD_FILES_TOTAL_BYTES || count > MAX_CLIPBOARD_FILES_COUNT)
    {
        Some((count, total_bytes))
    } else {
        None
    }
}

impl Desktop {
    pub(crate) fn sync_clipboard(&mut self, cx: &App) -> bool {
        let can_send_viewer = self.active_session().is_some_and(|tab| {
            tab.closed_notice.is_none() && tab.reconnecting.is_none() && tab.viewer.can_control
        });
        let can_send_host = !self.view_only
            && self
                .sharing
                .as_ref()
                .is_some_and(|sharing| !sharing.peers.is_empty());
        if !can_send_viewer && !can_send_host {
            return false;
        }
        let (hash, local) =
            match clipboard::read_local_clipboard_if_changed(cx, self.last_clipboard_hash) {
                ClipboardPoll::Empty => {
                    self.last_clipboard_hash = None;
                    return false;
                }
                ClipboardPoll::Unchanged => return false,
                ClipboardPoll::Changed { hash, content } => (hash, content),
            };
        self.last_clipboard_hash = Some(hash);
        match local {
            LocalClipboard::Data(data) => {
                let mut ui_changed = false;
                if let Some(tab) = self.active_session_mut()
                    && tab.closed_notice.is_none()
                    && tab.reconnecting.is_none()
                    && tab.viewer.can_control
                {
                    if tab.viewer.large_clipboard_prompt.take().is_some() {
                        ui_changed = true;
                    }
                    tab.viewer.connection.send_clipboard(data);
                } else if let Some(sharing) = &self.sharing
                    && !sharing.peers.is_empty()
                    && !self.view_only
                {
                    sharing.host.send_clipboard(data);
                }
                ui_changed
            }
            LocalClipboard::Files { entries, .. } => {
                let mut ui_changed = false;
                if let Some(tab) = self.active_session_mut()
                    && tab.closed_notice.is_none()
                    && tab.reconnecting.is_none()
                    && tab.viewer.can_control
                {
                    if tab.viewer.large_clipboard_prompt.take().is_some() {
                        ui_changed = true;
                    }
                    let _ = tab.viewer.connection.send_clipboard_files(entries);
                } else if let Some(sharing) = &self.sharing
                    && !sharing.peers.is_empty()
                    && !self.view_only
                {
                    sharing.host.send_clipboard_files(entries);
                }
                ui_changed
            }
            LocalClipboard::SkippedFiles => {
                // Files exceed auto-sync size/count limits: keep hash recorded so we neither
                // re-scan them on every poll tick nor downgrade them to filename text.
                // Offer an explicit inline "[Send anyway]" prompt on an active controllable session.
                if can_send_viewer
                    && let Some(paths) = clipboard::read_system_clipboard_files()
                    && let Some((file_count, total_bytes)) = inspect_large_clipboard_paths(&paths)
                    && let Some(tab) = self.active_session_mut()
                {
                    tab.viewer.large_clipboard_prompt = Some(LargeClipboardPrompt {
                        paths,
                        file_count,
                        total_bytes,
                        created_at: Instant::now(),
                    });
                    return true;
                }
                false
            }
        }
    }

    pub(crate) fn send_large_clipboard_anyway(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_session_mut() else {
            return;
        };
        if tab.closed_notice.is_some() || tab.reconnecting.is_some() {
            return;
        }
        let Some(prompt) = tab.viewer.large_clipboard_prompt.take() else {
            return;
        };
        if !tab.viewer.can_control {
            tab.viewer.transfer_notice = Some((
                i18n::tr().view_only_file_drop_disabled.into(),
                true,
                false,
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        match clipboard::collect_drop_entries(&prompt.paths) {
            Ok(entries) => {
                tab.viewer.transfer_notice = None;
                let _ = tab.viewer.connection.send_files(entries, None);
            }
            Err(error) => {
                tab.viewer.transfer_notice =
                    Some((format!("{error:#}"), true, false, Instant::now()));
            }
        }
        cx.notify();
    }

    pub(crate) fn dismiss_large_clipboard_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_session_mut()
            && tab.viewer.large_clipboard_prompt.take().is_some()
        {
            cx.notify();
        }
    }

    pub(crate) fn cancel_active_transfer(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_session_mut() {
            let _ = tab.viewer.connection.cancel_active_transfer();
            tab.viewer.transfer_progress = None;
            tab.viewer.transfer_notice = Some((
                i18n::tr().transfer_cancelled.into(),
                false,
                false,
                Instant::now(),
            ));
            cx.notify();
        }
    }

    pub(crate) fn drop_files(
        &mut self,
        paths: &gpui::ExternalPaths,
        drop_point: Option<(f32, f32)>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_session_mut() else {
            return;
        };
        if tab.closed_notice.is_some() || tab.reconnecting.is_some() {
            return;
        }
        if !tab.viewer.can_control {
            tab.viewer.transfer_notice = Some((
                i18n::tr().view_only_file_drop_disabled.into(),
                true,
                false,
                Instant::now(),
            ));
            cx.notify();
            return;
        }
        tab.viewer.large_clipboard_prompt = None;
        match clipboard::collect_drop_entries(paths.paths()) {
            Ok(entries) => {
                tab.viewer.transfer_notice = None;
                let _ = tab.viewer.connection.send_files(entries, drop_point);
            }
            Err(error) => {
                tab.viewer.transfer_notice =
                    Some((format!("{error:#}"), true, false, Instant::now()));
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::inspect_large_clipboard_paths;
    use remoters_core::session::MAX_CLIPBOARD_FILES_COUNT;

    #[test]
    fn inspect_large_clipboard_paths_detects_over_limit_selections() {
        let base = std::env::temp_dir().join(format!(
            "remoters-large-cb-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();

        // Small single file does not trigger the over-limit prompt.
        let small = base.join("small.txt");
        std::fs::write(&small, b"hello").unwrap();
        assert_eq!(inspect_large_clipboard_paths(&[small]), None);

        // Exceeding MAX_CLIPBOARD_FILES_COUNT triggers the prompt with exact count and bytes.
        let mut many = Vec::new();
        for i in 0..=(MAX_CLIPBOARD_FILES_COUNT + 1) {
            let p = base.join(format!("f-{i}.bin"));
            std::fs::write(&p, b"abcd").unwrap();
            many.push(p);
        }
        let detected = inspect_large_clipboard_paths(&many);
        assert_eq!(
            detected,
            Some((
                MAX_CLIPBOARD_FILES_COUNT + 2,
                ((MAX_CLIPBOARD_FILES_COUNT + 2) * 4) as u64
            ))
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
