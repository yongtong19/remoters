use std::{
    ffi::c_void,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
};

use gpui::{App, Window};
use tokio::sync::Notify;

use crate::i18n;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

const CMD_SHOW_WINDOW: u32 = 1;
const CMD_TOGGLE_SHARING: u32 = 2;
const CMD_COPY_INVITE: u32 = 3;
const CMD_QUIT: u32 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleSharing,
    CopyInvite,
    Quit,
}

impl TrayCommand {
    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            CMD_SHOW_WINDOW => Some(Self::ShowWindow),
            CMD_TOGGLE_SHARING => Some(Self::ToggleSharing),
            CMD_COPY_INVITE => Some(Self::CopyInvite),
            CMD_QUIT => Some(Self::Quit),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraySnapshot {
    pub sharing: bool,
    pub peers: usize,
    pub status_line: String,
    pub open_label: String,
    pub toggle_sharing_label: String,
    pub copy_invite_label: String,
    pub quit_label: String,
}

impl TraySnapshot {
    pub fn build(sharing: bool, peers: usize) -> Self {
        let s = i18n::tr();
        let status_line = if !sharing {
            s.tray_status_idle.to_owned()
        } else if peers == 0 {
            s.tray_status_waiting.to_owned()
        } else {
            i18n::fmt_tray_sharing_peers(peers)
        };
        let toggle_sharing_label = if sharing {
            s.tray_stop_sharing.to_owned()
        } else {
            s.tray_start_sharing.to_owned()
        };
        Self {
            sharing,
            peers,
            status_line,
            open_label: s.tray_open.to_owned(),
            toggle_sharing_label,
            copy_invite_label: s.tray_copy_invite.to_owned(),
            quit_label: s.tray_quit.to_owned(),
        }
    }
}

struct CallbackSink {
    tx: Sender<TrayCommand>,
    wake: Arc<Notify>,
}

#[allow(dead_code)]
extern "C" fn tray_native_callback(ctx: *mut c_void, raw_cmd: u32) {
    if ctx.is_null() {
        return;
    }
    let sink = unsafe { &*(ctx as *const CallbackSink) };
    if let Some(cmd) = TrayCommand::from_raw(raw_cmd) {
        let _ = sink.tx.send(cmd);
        sink.wake.notify_one();
    }
}

#[cfg(target_os = "macos")]
type PlatformBackend = macos::MacosTray;
#[cfg(target_os = "windows")]
type PlatformBackend = windows::WindowsTray;
#[cfg(target_os = "linux")]
type PlatformBackend = linux::LinuxTray;

pub struct TrayHandle {
    rx: Receiver<TrayCommand>,
    #[allow(dead_code)]
    sink_ptr: Option<*mut CallbackSink>,
    backend: PlatformBackend,
}

impl TrayHandle {
    pub fn start(wake: Arc<Notify>) -> Option<Self> {
        let (tx, rx) = channel();
        let snapshot = TraySnapshot::build(false, 0);

        #[cfg(target_os = "macos")]
        {
            let sink_ptr = Box::into_raw(Box::new(CallbackSink { tx, wake }));
            match macos::MacosTray::start(tray_native_callback, sink_ptr as *mut c_void, &snapshot)
            {
                Some(backend) => Some(Self {
                    rx,
                    sink_ptr: Some(sink_ptr),
                    backend,
                }),
                None => {
                    unsafe { drop(Box::from_raw(sink_ptr)) };
                    None
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            let sink_ptr = Box::into_raw(Box::new(CallbackSink { tx, wake }));
            match windows::WindowsTray::start(
                tray_native_callback,
                sink_ptr as *mut c_void,
                &snapshot,
            ) {
                Some(backend) => Some(Self {
                    rx,
                    sink_ptr: Some(sink_ptr),
                    backend,
                }),
                None => {
                    unsafe { drop(Box::from_raw(sink_ptr)) };
                    None
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            let backend = linux::LinuxTray::start(tx, wake, &snapshot)?;
            Some(Self {
                rx,
                sink_ptr: None,
                backend,
            })
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (tx, rx, wake, snapshot);
            None
        }
    }

    pub fn try_recv(&self) -> Option<TrayCommand> {
        self.rx.try_recv().ok()
    }

    pub fn update(&mut self, snapshot: &TraySnapshot) {
        self.backend.update(snapshot);
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.backend.destroy();
        if let Some(ptr) = self.sink_ptr.take() {
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }
}

pub fn hide_main_window(window: &mut Window, _cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        macos::hide_main_window();
    }
    #[cfg(target_os = "windows")]
    {
        windows::hide_main_window(window);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        window.minimize_window();
    }
}

pub fn show_main_window(window: &mut Window, _cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        macos::show_main_window();
        window.activate_window();
    }
    #[cfg(target_os = "windows")]
    {
        windows::show_main_window(window);
        window.activate_window();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        window.activate_window();
    }
}

#[cfg(test)]
mod tests {
    use super::{TrayCommand, TraySnapshot};
    use crate::i18n::{Locale, with_locale_for_test};

    #[test]
    fn tray_snapshot_formats_idle_waiting_and_peers_across_locales() {
        with_locale_for_test(Locale::En, || {
            let idle = TraySnapshot::build(false, 0);
            assert!(!idle.sharing);
            assert_eq!(idle.status_line, "Status: Idle");
            assert_eq!(idle.open_label, "Open Remote.rs");
            assert_eq!(idle.toggle_sharing_label, "Start Sharing");
            assert_eq!(idle.copy_invite_label, "Copy Address & Code");
            assert_eq!(idle.quit_label, "Quit Remote.rs");

            let waiting = TraySnapshot::build(true, 0);
            assert!(waiting.sharing);
            assert_eq!(waiting.status_line, "Sharing · Waiting for connection");
            assert_eq!(waiting.toggle_sharing_label, "Stop Sharing");

            let active = TraySnapshot::build(true, 2);
            assert_eq!(active.status_line, "Sharing · 2 connected");
        });

        with_locale_for_test(Locale::ZhCn, || {
            let idle = TraySnapshot::build(false, 0);
            assert_eq!(idle.status_line, "状态：空闲");
            assert_eq!(idle.toggle_sharing_label, "开始共享");

            let active = TraySnapshot::build(true, 1);
            assert_eq!(active.status_line, "正在共享 · 1 台已连接");
            assert_eq!(active.toggle_sharing_label, "停止共享");
        });

        assert_eq!(TrayCommand::from_raw(1), Some(TrayCommand::ShowWindow));
        assert_eq!(TrayCommand::from_raw(2), Some(TrayCommand::ToggleSharing));
        assert_eq!(TrayCommand::from_raw(3), Some(TrayCommand::CopyInvite));
        assert_eq!(TrayCommand::from_raw(4), Some(TrayCommand::Quit));
        assert_eq!(TrayCommand::from_raw(99), None);
    }
}
