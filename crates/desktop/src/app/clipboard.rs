use std::time::Instant;

use gpui::{App, Context};

use crate::{
    clipboard::{self, ClipboardPoll, LocalClipboard},
    i18n,
};

use super::state::Desktop;

impl Desktop {
    pub(crate) fn sync_clipboard(&mut self, cx: &App) {
        let can_send_viewer = self
            .active_session()
            .is_some_and(|tab| tab.closed_notice.is_none() && tab.viewer.can_control);
        let can_send_host = !self.view_only
            && self
                .sharing
                .as_ref()
                .is_some_and(|sharing| !sharing.peers.is_empty());
        if !can_send_viewer && !can_send_host {
            return;
        }
        let (hash, local) =
            match clipboard::read_local_clipboard_if_changed(cx, self.last_clipboard_hash) {
                ClipboardPoll::Empty => {
                    self.last_clipboard_hash = None;
                    return;
                }
                ClipboardPoll::Unchanged => return,
                ClipboardPoll::Changed { hash, content } => (hash, content),
            };
        self.last_clipboard_hash = Some(hash);
        match local {
            LocalClipboard::Data(data) => {
                if let Some(tab) = self.active_session()
                    && tab.closed_notice.is_none()
                    && tab.viewer.can_control
                {
                    tab.viewer.connection.send_clipboard(data);
                } else if let Some(sharing) = &self.sharing
                    && !sharing.peers.is_empty()
                    && !self.view_only
                {
                    sharing.host.send_clipboard(data);
                }
            }
            LocalClipboard::Files { entries, .. } => {
                if let Some(tab) = self.active_session()
                    && tab.closed_notice.is_none()
                    && tab.viewer.can_control
                {
                    tab.viewer.connection.send_clipboard_files(entries);
                } else if let Some(sharing) = &self.sharing
                    && !sharing.peers.is_empty()
                    && !self.view_only
                {
                    sharing.host.send_clipboard_files(entries);
                }
            }
            LocalClipboard::SkippedFiles => {
                // Files exceed auto-sync size/count limits: keep hash recorded so we neither
                // re-scan them on every poll tick nor downgrade them to filename text.
            }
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
        if tab.closed_notice.is_some() {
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
        match clipboard::collect_drop_entries(paths.paths()) {
            Ok(entries) => {
                let count = entries.len();
                tab.viewer.transfer_notice =
                    Some((i18n::fmt_sending_files(count), false, true, Instant::now()));
                tab.viewer.connection.send_files(entries, drop_point);
            }
            Err(error) => {
                tab.viewer.transfer_notice =
                    Some((format!("{error:#}"), true, false, Instant::now()));
            }
        }
        cx.notify();
    }
}
