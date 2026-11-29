use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT},
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, HICON, IDI_APPLICATION,
                LoadIconW, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow,
                TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
                WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
            },
        },
    },
    core::PCWSTR,
};

use crate::{cli::LocaleId, i18n};

pub const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 10;

const TRAY_ICON_ID: u32 = 1;
const IDM_OPEN: usize = 2001;
const IDM_TOGGLE_SHARE: usize = 2002;
const IDM_QUIT: usize = 2003;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    OpenWindow,
    ToggleSharing,
    Quit,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (slot, ch) in dst.iter_mut().take(127).zip(text.encode_utf16()) {
        *slot = ch;
    }
}

pub struct TrayIcon {
    owner: HWND,
    nid: NOTIFYICONDATAW,
    installed: bool,
    locale: LocaleId,
}

impl Default for TrayIcon {
    fn default() -> Self {
        Self {
            owner: HWND::default(),
            nid: NOTIFYICONDATAW::default(),
            installed: false,
            locale: LocaleId::En,
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.uninstall();
    }
}

impl TrayIcon {
    pub fn install(&mut self, owner: HWND, icon: Option<HICON>, locale: LocaleId) -> bool {
        if owner.0.is_null() || self.installed {
            return self.installed;
        }
        self.owner = owner;
        self.locale = locale;

        let hicon =
            icon.unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() });

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: owner,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        write_tip(&mut nid.szTip, "Remote.rs");

        self.installed = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        self.nid = nid;
        self.installed
    }

    pub fn uninstall(&mut self) {
        if self.installed {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            }
            self.installed = false;
        }
    }

    pub fn update_locale(&mut self, locale: LocaleId, sharing_active: bool) {
        self.locale = locale;
        if !self.installed {
            return;
        }
        let s = i18n::strings_for(locale);
        let tip = format!(
            "{} — {}",
            s.app_name,
            if sharing_active {
                s.status_sharing
            } else {
                s.status_online
            }
        );
        write_tip(&mut self.nid.szTip, &tip);
        self.nid.uFlags = NIF_TIP;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.nid);
        }
    }

    pub fn locale(&self) -> LocaleId {
        self.locale
    }

    pub fn handle_callback_detached<F: FnMut(TrayCommand)>(
        owner: HWND,
        locale: LocaleId,
        lparam: LPARAM,
        mut on_cmd: F,
    ) {
        let ev = (lparam.0 as u32) & 0xFFFF;
        if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
            on_cmd(TrayCommand::OpenWindow);
            return;
        }
        if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
            let s = i18n::strings_for(locale);
            unsafe {
                let Ok(menu) = CreatePopupMenu() else {
                    return;
                };
                let open_w = to_wide_null(s.tray_open);
                let toggle_w = to_wide_null(s.tray_toggle_sharing);
                let quit_w = to_wide_null(s.tray_quit);
                let _ = AppendMenuW(menu, MF_STRING, IDM_OPEN, PCWSTR(open_w.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, IDM_TOGGLE_SHARE, PCWSTR(toggle_w.as_ptr()));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, IDM_QUIT, PCWSTR(quit_w.as_ptr()));

                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(owner);
                let selected = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                    pt.x,
                    pt.y,
                    Some(0),
                    owner,
                    None,
                );
                let _ = PostMessageW(Some(owner), WM_NULL, Default::default(), Default::default());
                let _ = DestroyMenu(menu);

                match selected.0 as usize {
                    IDM_OPEN => on_cmd(TrayCommand::OpenWindow),
                    IDM_TOGGLE_SHARE => on_cmd(TrayCommand::ToggleSharing),
                    IDM_QUIT => on_cmd(TrayCommand::Quit),
                    _ => {}
                }
            }
        }
    }
}
