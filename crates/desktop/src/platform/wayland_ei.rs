//! Dynamic `libei.so.1` Emulated Input (EIS) client for Wayland remote desktop input.
//!
//! Bypasses `xdg-desktop-portal`'s legacy `NotifyPointerMotionAbsolute` coordinate mismatch on
//! HiDPI-scaled Mutter monitors by talking directly to the compositor's EIS socket obtained via
//! `org.freedesktop.portal.RemoteDesktop.ConnectToEIS`.

#[cfg(target_os = "linux")]
use core::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
#[cfg(target_os = "linux")]
use std::{
    ffi::CString,
    os::fd::{IntoRawFd, OwnedFd},
    ptr,
    sync::OnceLock,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use anyhow::{Result, anyhow, bail, ensure};

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EiRegionRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// Maps normalized `[0.0, 1.0]` coordinates into an `ei_region`'s compositor coordinate space.
#[cfg(any(target_os = "linux", test))]
pub fn map_normalized_to_region(nx: f64, ny: f64, region: EiRegionRect) -> (f64, f64) {
    let cx = if nx.is_finite() {
        nx.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cy = if ny.is_finite() {
        ny.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let x = f64::from(region.x) + cx * f64::from(region.width.saturating_sub(1));
    let y = f64::from(region.y) + cy * f64::from(region.height.saturating_sub(1));
    (x, y)
}

#[cfg(target_os = "linux")]
pub fn is_available() -> bool {
    imp::LibEi::get().is_ok()
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
pub fn is_available() -> bool {
    false
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    const RTLD_NOW: c_int = 2;

    const POLLIN: i16 = 0x0001;
    const POLLERR: i16 = 0x0008;
    const POLLHUP: i16 = 0x0010;

    // Binary-verified `libei.so.1` enum `ei_event_type` values.
    const EI_EVENT_CONNECT: c_int = 1;
    const EI_EVENT_DISCONNECT: c_int = 2;
    const EI_EVENT_SEAT_ADDED: c_int = 3;
    const EI_EVENT_SEAT_REMOVED: c_int = 4;
    const EI_EVENT_DEVICE_ADDED: c_int = 5;
    const EI_EVENT_DEVICE_REMOVED: c_int = 6;
    const EI_EVENT_DEVICE_PAUSED: c_int = 7;
    const EI_EVENT_DEVICE_RESUMED: c_int = 8;

    // Binary-verified `libei.so.1` enum `ei_device_capability` bitflags.
    #[allow(dead_code)]
    const EI_DEVICE_CAP_POINTER: c_uint = 1;
    const EI_DEVICE_CAP_POINTER_ABSOLUTE: c_uint = 2;
    const EI_DEVICE_CAP_KEYBOARD: c_uint = 4;
    #[allow(dead_code)]
    const EI_DEVICE_CAP_TOUCH: c_uint = 8;
    const EI_DEVICE_CAP_SCROLL: c_uint = 16;
    const EI_DEVICE_CAP_BUTTON: c_uint = 32;

    #[repr(C)]
    pub(super) struct Ei {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub(super) struct EiSeat {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub(super) struct EiDevice {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub(super) struct EiRegion {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub(super) struct EiEvent {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    }

    pub(super) struct LibEi {
        ei_new_sender: unsafe extern "C" fn(*mut c_void) -> *mut Ei,
        ei_configure_name: unsafe extern "C" fn(*mut Ei, *const c_char),
        ei_setup_backend_fd: unsafe extern "C" fn(*mut Ei, c_int) -> c_int,
        ei_get_fd: unsafe extern "C" fn(*mut Ei) -> c_int,
        ei_dispatch: unsafe extern "C" fn(*mut Ei),
        ei_get_event: unsafe extern "C" fn(*mut Ei) -> *mut EiEvent,
        ei_event_get_type: unsafe extern "C" fn(*mut EiEvent) -> c_int,
        ei_event_get_seat: unsafe extern "C" fn(*mut EiEvent) -> *mut EiSeat,
        ei_event_get_device: unsafe extern "C" fn(*mut EiEvent) -> *mut EiDevice,
        ei_event_unref: unsafe extern "C" fn(*mut EiEvent) -> *mut EiEvent,
        ei_seat_ref: unsafe extern "C" fn(*mut EiSeat) -> *mut EiSeat,
        ei_seat_unref: unsafe extern "C" fn(*mut EiSeat) -> *mut EiSeat,
        ei_seat_bind_capabilities: unsafe extern "C" fn(*mut EiSeat, ...),
        ei_device_ref: unsafe extern "C" fn(*mut EiDevice) -> *mut EiDevice,
        ei_device_unref: unsafe extern "C" fn(*mut EiDevice) -> *mut EiDevice,
        ei_device_has_capability: unsafe extern "C" fn(*mut EiDevice, c_uint) -> bool,
        ei_device_get_region: unsafe extern "C" fn(*mut EiDevice, usize) -> *mut EiRegion,
        ei_region_get_x: unsafe extern "C" fn(*mut EiRegion) -> u32,
        ei_region_get_y: unsafe extern "C" fn(*mut EiRegion) -> u32,
        ei_region_get_width: unsafe extern "C" fn(*mut EiRegion) -> u32,
        ei_region_get_height: unsafe extern "C" fn(*mut EiRegion) -> u32,
        ei_region_get_physical_scale: unsafe extern "C" fn(*mut EiRegion) -> f64,
        ei_region_get_mapping_id: unsafe extern "C" fn(*mut EiRegion) -> *const c_char,
        ei_device_start_emulating: unsafe extern "C" fn(*mut EiDevice, u32),
        ei_device_stop_emulating: unsafe extern "C" fn(*mut EiDevice),
        ei_device_pointer_motion_absolute: unsafe extern "C" fn(*mut EiDevice, f64, f64),
        ei_device_button_button: unsafe extern "C" fn(*mut EiDevice, u32, bool),
        ei_device_scroll_discrete: unsafe extern "C" fn(*mut EiDevice, i32, i32),
        ei_device_keyboard_key: unsafe extern "C" fn(*mut EiDevice, u32, bool),
        ei_device_frame: unsafe extern "C" fn(*mut EiDevice, u64),
        ei_now: unsafe extern "C" fn(*mut Ei) -> u64,
        ei_disconnect: unsafe extern "C" fn(*mut Ei),
        ei_unref: unsafe extern "C" fn(*mut Ei) -> *mut Ei,
    }

    // SAFETY: `libei` function pointers resolved from `dlopen` stay valid for the process lifetime.
    unsafe impl Send for LibEi {}
    unsafe impl Sync for LibEi {}

    unsafe fn load_symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T> {
        let sym = unsafe { dlsym(handle, name.as_ptr()) };
        ensure!(
            !sym.is_null(),
            "Missing symbol {:?} in libei.so.1.",
            name.to_string_lossy()
        );
        Ok(unsafe { ptr::read((&sym as *const *mut c_void).cast::<T>()) })
    }

    impl LibEi {
        pub(super) fn get() -> Result<&'static Self> {
            static CELL: OnceLock<std::result::Result<LibEi, String>> = OnceLock::new();
            CELL.get_or_init(|| unsafe { Self::load() }.map_err(|err| format!("{err:#}")))
                .as_ref()
                .map_err(|err| anyhow!("{err}"))
        }

        unsafe fn load() -> Result<Self> {
            let handle = unsafe { dlopen(c"libei.so.1".as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                let err_ptr = unsafe { dlerror() };
                let msg = if err_ptr.is_null() {
                    "unknown dlopen error".to_owned()
                } else {
                    unsafe { CStr::from_ptr(err_ptr) }
                        .to_string_lossy()
                        .into_owned()
                };
                bail!("Could not load libei.so.1: {msg}");
            }
            unsafe {
                Ok(Self {
                    ei_new_sender: load_symbol(handle, c"ei_new_sender")?,
                    ei_configure_name: load_symbol(handle, c"ei_configure_name")?,
                    ei_setup_backend_fd: load_symbol(handle, c"ei_setup_backend_fd")?,
                    ei_get_fd: load_symbol(handle, c"ei_get_fd")?,
                    ei_dispatch: load_symbol(handle, c"ei_dispatch")?,
                    ei_get_event: load_symbol(handle, c"ei_get_event")?,
                    ei_event_get_type: load_symbol(handle, c"ei_event_get_type")?,
                    ei_event_get_seat: load_symbol(handle, c"ei_event_get_seat")?,
                    ei_event_get_device: load_symbol(handle, c"ei_event_get_device")?,
                    ei_event_unref: load_symbol(handle, c"ei_event_unref")?,
                    ei_seat_ref: load_symbol(handle, c"ei_seat_ref")?,
                    ei_seat_unref: load_symbol(handle, c"ei_seat_unref")?,
                    ei_seat_bind_capabilities: load_symbol(handle, c"ei_seat_bind_capabilities")?,
                    ei_device_ref: load_symbol(handle, c"ei_device_ref")?,
                    ei_device_unref: load_symbol(handle, c"ei_device_unref")?,
                    ei_device_has_capability: load_symbol(handle, c"ei_device_has_capability")?,
                    ei_device_get_region: load_symbol(handle, c"ei_device_get_region")?,
                    ei_region_get_x: load_symbol(handle, c"ei_region_get_x")?,
                    ei_region_get_y: load_symbol(handle, c"ei_region_get_y")?,
                    ei_region_get_width: load_symbol(handle, c"ei_region_get_width")?,
                    ei_region_get_height: load_symbol(handle, c"ei_region_get_height")?,
                    ei_region_get_physical_scale: load_symbol(
                        handle,
                        c"ei_region_get_physical_scale",
                    )?,
                    ei_region_get_mapping_id: load_symbol(handle, c"ei_region_get_mapping_id")?,
                    ei_device_start_emulating: load_symbol(handle, c"ei_device_start_emulating")?,
                    ei_device_stop_emulating: load_symbol(handle, c"ei_device_stop_emulating")?,
                    ei_device_pointer_motion_absolute: load_symbol(
                        handle,
                        c"ei_device_pointer_motion_absolute",
                    )?,
                    ei_device_button_button: load_symbol(handle, c"ei_device_button_button")?,
                    ei_device_scroll_discrete: load_symbol(handle, c"ei_device_scroll_discrete")?,
                    ei_device_keyboard_key: load_symbol(handle, c"ei_device_keyboard_key")?,
                    ei_device_frame: load_symbol(handle, c"ei_device_frame")?,
                    ei_now: load_symbol(handle, c"ei_now")?,
                    ei_disconnect: load_symbol(handle, c"ei_disconnect")?,
                    ei_unref: load_symbol(handle, c"ei_unref")?,
                })
            }
        }
    }

    struct DeviceSlot {
        ptr: *mut EiDevice,
        emulating: bool,
    }

    impl DeviceSlot {
        fn empty() -> Self {
            Self {
                ptr: ptr::null_mut(),
                emulating: false,
            }
        }

        unsafe fn replace(&mut self, lib: &LibEi, dev: *mut EiDevice) {
            unsafe {
                self.clear(lib);
                if !dev.is_null() {
                    self.ptr = (lib.ei_device_ref)(dev);
                }
            }
        }

        unsafe fn clear(&mut self, lib: &LibEi) {
            if !self.ptr.is_null() {
                if self.emulating {
                    unsafe { (lib.ei_device_stop_emulating)(self.ptr) };
                }
                unsafe { (lib.ei_device_unref)(self.ptr) };
                self.ptr = ptr::null_mut();
            }
            self.emulating = false;
        }

        fn matches(&self, dev: *mut EiDevice) -> bool {
            !self.ptr.is_null() && self.ptr == dev
        }
    }

    pub struct EiClient {
        lib: &'static LibEi,
        ei: *mut Ei,
        seat: *mut EiSeat,
        target_mapping_id: Option<String>,
        pointer_abs_dev: DeviceSlot,
        button_dev: DeviceSlot,
        scroll_dev: DeviceSlot,
        keyboard_dev: DeviceSlot,
        region: Option<EiRegionRect>,
        region_mapping_id: Option<String>,
        next_seq: u32,
        disconnected: bool,
    }

    // SAFETY: `EiClient` is owned exclusively by the single-threaded `wayland-portal-input` worker.
    unsafe impl Send for EiClient {}

    impl EiClient {
        pub fn connect(fd: OwnedFd, target_mapping_id: Option<String>) -> Result<Self> {
            let lib = LibEi::get()?;
            let ei = unsafe { (lib.ei_new_sender)(ptr::null_mut()) };
            ensure!(!ei.is_null(), "ei_new_sender returned NULL.");

            let name = CString::new("Remoters").expect("valid client name");
            unsafe { (lib.ei_configure_name)(ei, name.as_ptr()) };

            let raw_fd = fd.into_raw_fd();
            let rc = unsafe { (lib.ei_setup_backend_fd)(ei, raw_fd) };
            if rc != 0 {
                unsafe { (lib.ei_unref)(ei) };
                bail!("ei_setup_backend_fd failed with code {rc}.");
            }

            let mut client = Self {
                lib,
                ei,
                seat: ptr::null_mut(),
                target_mapping_id,
                pointer_abs_dev: DeviceSlot::empty(),
                button_dev: DeviceSlot::empty(),
                scroll_dev: DeviceSlot::empty(),
                keyboard_dev: DeviceSlot::empty(),
                region: None,
                region_mapping_id: None,
                next_seq: 1,
                disconnected: false,
            };

            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline && !client.disconnected {
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, 25) as i32;
                client.poll_events(remaining_ms);
                if client.pointer_abs_dev.emulating && client.region.is_some() {
                    break;
                }
            }

            ensure!(
                !client.disconnected,
                "EIS backend disconnected during initial handshake."
            );
            ensure!(
                client.pointer_abs_dev.emulating && client.region.is_some(),
                "EIS handshake did not yield a resumed absolute pointer device with a valid region (region={:?}).",
                client.region
            );

            if let Some(region) = client.region {
                eprintln!(
                    "Wayland EIS active: region=({}, {}, {}x{}, scale={}, mapping_id={})",
                    region.x,
                    region.y,
                    region.width,
                    region.height,
                    region.scale,
                    client.region_mapping_id.as_deref().unwrap_or("<none>"),
                );
            }
            Ok(client)
        }

        pub fn poll_events(&mut self, timeout_ms: i32) -> bool {
            if self.disconnected {
                return false;
            }
            let fd = unsafe { (self.lib.ei_get_fd)(self.ei) };
            if fd >= 0 {
                let mut pfd = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
                if (pfd.revents & (POLLERR | POLLHUP)) != 0 {
                    self.disconnected = true;
                    return false;
                }
                if ready > 0 && (pfd.revents & POLLIN) != 0 {
                    unsafe { (self.lib.ei_dispatch)(self.ei) };
                }
            }
            self.drain_events();
            !self.disconnected
        }

        fn drain_events(&mut self) {
            loop {
                let ev = unsafe { (self.lib.ei_get_event)(self.ei) };
                if ev.is_null() {
                    break;
                }
                self.handle_event(ev);
                unsafe { (self.lib.ei_event_unref)(ev) };
            }
        }

        fn handle_event(&mut self, ev: *mut EiEvent) {
            let kind = unsafe { (self.lib.ei_event_get_type)(ev) };
            match kind {
                EI_EVENT_CONNECT => {}
                EI_EVENT_DISCONNECT => {
                    self.disconnected = true;
                }
                EI_EVENT_SEAT_ADDED => {
                    let seat = unsafe { (self.lib.ei_event_get_seat)(ev) };
                    if !seat.is_null() {
                        unsafe {
                            if !self.seat.is_null() {
                                (self.lib.ei_seat_unref)(self.seat);
                            }
                            self.seat = (self.lib.ei_seat_ref)(seat);
                            (self.lib.ei_seat_bind_capabilities)(
                                seat,
                                EI_DEVICE_CAP_POINTER_ABSOLUTE,
                                EI_DEVICE_CAP_BUTTON,
                                EI_DEVICE_CAP_SCROLL,
                                EI_DEVICE_CAP_KEYBOARD,
                                0usize,
                            );
                        }
                    }
                }
                EI_EVENT_SEAT_REMOVED => {
                    let seat = unsafe { (self.lib.ei_event_get_seat)(ev) };
                    if !self.seat.is_null() && self.seat == seat {
                        unsafe { (self.lib.ei_seat_unref)(self.seat) };
                        self.seat = ptr::null_mut();
                    }
                }
                EI_EVENT_DEVICE_ADDED => {
                    let dev = unsafe { (self.lib.ei_event_get_device)(ev) };
                    if !dev.is_null() {
                        self.register_device(dev);
                    }
                }
                EI_EVENT_DEVICE_REMOVED => {
                    let dev = unsafe { (self.lib.ei_event_get_device)(ev) };
                    if !dev.is_null() {
                        unsafe {
                            if self.pointer_abs_dev.matches(dev) {
                                self.pointer_abs_dev.clear(self.lib);
                                self.region = None;
                                self.region_mapping_id = None;
                            }
                            if self.button_dev.matches(dev) {
                                self.button_dev.clear(self.lib);
                            }
                            if self.scroll_dev.matches(dev) {
                                self.scroll_dev.clear(self.lib);
                            }
                            if self.keyboard_dev.matches(dev) {
                                self.keyboard_dev.clear(self.lib);
                            }
                        }
                    }
                }
                EI_EVENT_DEVICE_PAUSED => {
                    let dev = unsafe { (self.lib.ei_event_get_device)(ev) };
                    if self.pointer_abs_dev.matches(dev) {
                        self.pointer_abs_dev.emulating = false;
                    }
                    if self.button_dev.matches(dev) {
                        self.button_dev.emulating = false;
                    }
                    if self.scroll_dev.matches(dev) {
                        self.scroll_dev.emulating = false;
                    }
                    if self.keyboard_dev.matches(dev) {
                        self.keyboard_dev.emulating = false;
                    }
                }
                EI_EVENT_DEVICE_RESUMED => {
                    let dev = unsafe { (self.lib.ei_event_get_device)(ev) };
                    if !dev.is_null() {
                        let any_match = self.pointer_abs_dev.matches(dev)
                            || self.button_dev.matches(dev)
                            || self.scroll_dev.matches(dev)
                            || self.keyboard_dev.matches(dev);
                        if any_match {
                            let seq = self.next_seq;
                            self.next_seq = self.next_seq.wrapping_add(1).max(1);
                            unsafe { (self.lib.ei_device_start_emulating)(dev, seq) };
                            if self.pointer_abs_dev.matches(dev) {
                                self.pointer_abs_dev.emulating = true;
                            }
                            if self.button_dev.matches(dev) {
                                self.button_dev.emulating = true;
                            }
                            if self.scroll_dev.matches(dev) {
                                self.scroll_dev.emulating = true;
                            }
                            if self.keyboard_dev.matches(dev) {
                                self.keyboard_dev.emulating = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        fn register_device(&mut self, dev: *mut EiDevice) {
            unsafe {
                if (self.lib.ei_device_has_capability)(dev, EI_DEVICE_CAP_POINTER_ABSOLUTE)
                    && let Some((rect, mapping_id)) = self.select_device_region(dev)
                {
                    self.pointer_abs_dev.replace(self.lib, dev);
                    self.region = Some(rect);
                    self.region_mapping_id = mapping_id;
                }
                if (self.lib.ei_device_has_capability)(dev, EI_DEVICE_CAP_BUTTON) {
                    self.button_dev.replace(self.lib, dev);
                }
                if (self.lib.ei_device_has_capability)(dev, EI_DEVICE_CAP_SCROLL) {
                    self.scroll_dev.replace(self.lib, dev);
                }
                if (self.lib.ei_device_has_capability)(dev, EI_DEVICE_CAP_KEYBOARD) {
                    self.keyboard_dev.replace(self.lib, dev);
                }
            }
        }

        unsafe fn select_device_region(
            &self,
            dev: *mut EiDevice,
        ) -> Option<(EiRegionRect, Option<String>)> {
            let mut fallback: Option<(EiRegionRect, Option<String>)> = None;
            let mut idx = 0usize;
            loop {
                let reg = unsafe { (self.lib.ei_device_get_region)(dev, idx) };
                if reg.is_null() {
                    break;
                }
                idx += 1;
                let width = unsafe { (self.lib.ei_region_get_width)(reg) };
                let height = unsafe { (self.lib.ei_region_get_height)(reg) };
                if width < 2 || height < 2 {
                    continue;
                }
                let x = unsafe { (self.lib.ei_region_get_x)(reg) };
                let y = unsafe { (self.lib.ei_region_get_y)(reg) };
                let scale = unsafe { (self.lib.ei_region_get_physical_scale)(reg) };
                let mid_ptr = unsafe { (self.lib.ei_region_get_mapping_id)(reg) };
                let mid = (!mid_ptr.is_null()).then(|| {
                    unsafe { CStr::from_ptr(mid_ptr) }
                        .to_string_lossy()
                        .into_owned()
                });
                let rect = EiRegionRect {
                    x,
                    y,
                    width,
                    height,
                    scale,
                };
                if self.target_mapping_id.is_some() && mid == self.target_mapping_id {
                    return Some((rect, mid));
                }
                if fallback.is_none() {
                    fallback = Some((rect, mid));
                }
            }
            fallback
        }

        pub fn pointer_motion_normalized(&mut self, nx: f64, ny: f64) {
            if self.pointer_abs_dev.emulating
                && !self.pointer_abs_dev.ptr.is_null()
                && let Some(region) = self.region
            {
                let (x, y) = map_normalized_to_region(nx, ny, region);
                unsafe {
                    (self.lib.ei_device_pointer_motion_absolute)(self.pointer_abs_dev.ptr, x, y);
                    let now = (self.lib.ei_now)(self.ei);
                    (self.lib.ei_device_frame)(self.pointer_abs_dev.ptr, now);
                }
            }
        }

        pub fn pointer_button(&mut self, evdev_button: u32, down: bool) {
            if self.button_dev.emulating && !self.button_dev.ptr.is_null() {
                unsafe {
                    (self.lib.ei_device_button_button)(self.button_dev.ptr, evdev_button, down);
                    let now = (self.lib.ei_now)(self.ei);
                    (self.lib.ei_device_frame)(self.button_dev.ptr, now);
                }
            }
        }

        pub fn pointer_scroll_discrete(&mut self, v_steps: i32, h_steps: i32) {
            if self.scroll_dev.emulating && !self.scroll_dev.ptr.is_null() {
                unsafe {
                    (self.lib.ei_device_scroll_discrete)(
                        self.scroll_dev.ptr,
                        h_steps.saturating_mul(120),
                        v_steps.saturating_mul(120),
                    );
                    let now = (self.lib.ei_now)(self.ei);
                    (self.lib.ei_device_frame)(self.scroll_dev.ptr, now);
                }
            }
        }

        pub fn keyboard_key(&mut self, evdev_keycode: u32, down: bool) {
            if self.keyboard_dev.emulating && !self.keyboard_dev.ptr.is_null() {
                unsafe {
                    (self.lib.ei_device_keyboard_key)(self.keyboard_dev.ptr, evdev_keycode, down);
                    let now = (self.lib.ei_now)(self.ei);
                    (self.lib.ei_device_frame)(self.keyboard_dev.ptr, now);
                }
            }
        }
    }

    impl Drop for EiClient {
        fn drop(&mut self) {
            let mut stopped = Vec::new();
            for slot in [
                &mut self.pointer_abs_dev,
                &mut self.button_dev,
                &mut self.scroll_dev,
                &mut self.keyboard_dev,
            ] {
                if !slot.ptr.is_null() {
                    if slot.emulating && !stopped.contains(&slot.ptr) {
                        unsafe { (self.lib.ei_device_stop_emulating)(slot.ptr) };
                        stopped.push(slot.ptr);
                    }
                    slot.emulating = false;
                    unsafe { (self.lib.ei_device_unref)(slot.ptr) };
                    slot.ptr = ptr::null_mut();
                }
            }
            if !self.seat.is_null() {
                unsafe { (self.lib.ei_seat_unref)(self.seat) };
                self.seat = ptr::null_mut();
            }
            if !self.ei.is_null() {
                unsafe {
                    (self.lib.ei_disconnect)(self.ei);
                    (self.lib.ei_unref)(self.ei);
                }
                self.ei = ptr::null_mut();
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::EiClient;

#[cfg(test)]
mod tests {
    use super::{EiRegionRect, map_normalized_to_region};

    #[test]
    fn maps_normalized_coordinates_into_ei_regions() {
        let region_4k = EiRegionRect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            scale: 2.0,
        };
        assert_eq!(map_normalized_to_region(0.0, 0.0, region_4k), (0.0, 0.0));
        assert_eq!(
            map_normalized_to_region(1.0, 1.0, region_4k),
            (3839.0, 2159.0)
        );
        let (cx, cy) = map_normalized_to_region(0.5, 0.5, region_4k);
        assert!((cx - 1919.5).abs() < 1e-6);
        assert!((cy - 1079.5).abs() < 1e-6);

        let region_1080p = EiRegionRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 2.0,
        };
        assert_eq!(
            map_normalized_to_region(1.0, 1.0, region_1080p),
            (1919.0, 1079.0)
        );

        let offset_region = EiRegionRect {
            x: 1920,
            y: 120,
            width: 2560,
            height: 1440,
            scale: 1.5,
        };
        assert_eq!(
            map_normalized_to_region(-0.5, 2.0, offset_region),
            (1920.0, 120.0 + 1439.0)
        );
        assert_eq!(
            map_normalized_to_region(0.5, 0.5, offset_region),
            (1920.0 + 2559.0 * 0.5, 120.0 + 1439.0 * 0.5)
        );
    }
}
