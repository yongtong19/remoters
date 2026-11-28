use std::{
    ffi::{CString, c_void},
    ptr,
};

use super::TraySnapshot;

type NativeCallback = extern "C" fn(*mut c_void, u32);

unsafe extern "C" {
    fn remoters_macos_tray_create(cb: NativeCallback, ctx: *mut c_void) -> *mut c_void;
    fn remoters_macos_tray_update(
        handle: *mut c_void,
        sharing: bool,
        status_utf8: *const std::ffi::c_char,
        open_utf8: *const std::ffi::c_char,
        toggle_utf8: *const std::ffi::c_char,
        copy_utf8: *const std::ffi::c_char,
        quit_utf8: *const std::ffi::c_char,
    );
    fn remoters_macos_tray_destroy(handle: *mut c_void);
    fn remoters_macos_hide_main_window();
    fn remoters_macos_show_main_window();
}

pub struct MacosTray {
    handle: *mut c_void,
}

impl MacosTray {
    pub fn start(
        cb: NativeCallback,
        ctx: *mut c_void,
        initial: &TraySnapshot,
    ) -> Option<Self> {
        let handle = unsafe { remoters_macos_tray_create(cb, ctx) };
        if handle.is_null() {
            return None;
        }
        let mut tray = Self { handle };
        tray.update(initial);
        Some(tray)
    }

    pub fn update(&mut self, snapshot: &TraySnapshot) {
        if self.handle.is_null() {
            return;
        }
        let status = CString::new(snapshot.status_line.as_str()).ok();
        let open = CString::new(snapshot.open_label.as_str()).ok();
        let toggle = CString::new(snapshot.toggle_sharing_label.as_str()).ok();
        let copy = CString::new(snapshot.copy_invite_label.as_str()).ok();
        let quit = CString::new(snapshot.quit_label.as_str()).ok();
        unsafe {
            remoters_macos_tray_update(
                self.handle,
                snapshot.sharing,
                status.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                open.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                toggle.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                copy.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                quit.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            );
        }
    }

    pub fn destroy(&mut self) {
        if !self.handle.is_null() {
            let handle = self.handle;
            self.handle = ptr::null_mut();
            unsafe { remoters_macos_tray_destroy(handle) };
        }
    }
}

pub fn hide_main_window() {
    unsafe { remoters_macos_hide_main_window() };
}

pub fn show_main_window() {
    unsafe { remoters_macos_show_main_window() };
}
