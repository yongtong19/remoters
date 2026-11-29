#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsoleSessionState {
    pub is_loginwindow: bool,
    pub console_uid: Option<u32>,
    pub screen_locked: bool,
}

unsafe extern "C" {
    fn remoters_macos_is_screen_locked() -> bool;
    fn remoters_macos_wake_display();
    fn remoters_macos_prevent_display_sleep_begin() -> u32;
    fn remoters_macos_prevent_display_sleep_end(assertion_id: u32);
    fn remoters_macos_console_uid(out_is_loginwindow: *mut bool, out_locked: *mut bool) -> i32;
}

pub fn is_screen_locked() -> bool {
    unsafe { remoters_macos_is_screen_locked() }
}

pub fn wake_display_once() {
    unsafe { remoters_macos_wake_display() };
}

pub fn query_console_session() -> ConsoleSessionState {
    let mut is_loginwindow = false;
    let mut screen_locked = false;
    let raw_uid = unsafe { remoters_macos_console_uid(&mut is_loginwindow, &mut screen_locked) };
    let console_uid = if is_loginwindow || raw_uid < 0 {
        None
    } else {
        u32::try_from(raw_uid).ok()
    };
    ConsoleSessionState {
        is_loginwindow,
        console_uid,
        screen_locked,
    }
}

/// Holds an `IOPMAssertion` preventing idle display sleep strictly while at least one
/// remote viewer broadcast is active; dropped immediately on teardown so battery is unaffected.
pub struct ActiveDisplayAwakeGuard {
    assertion_id: u32,
}

impl ActiveDisplayAwakeGuard {
    pub fn acquire() -> Option<Self> {
        let assertion_id = unsafe { remoters_macos_prevent_display_sleep_begin() };
        (assertion_id != 0).then_some(Self { assertion_id })
    }
}

impl Drop for ActiveDisplayAwakeGuard {
    fn drop(&mut self) {
        unsafe { remoters_macos_prevent_display_sleep_end(self.assertion_id) };
    }
}
