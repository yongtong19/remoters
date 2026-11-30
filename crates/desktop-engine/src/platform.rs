use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
#[cfg(target_os = "macos")]
use enigo::Coordinate;
#[cfg(not(target_os = "linux"))]
use enigo::Keyboard;
use enigo::{Axis, Direction, Enigo, Mouse, Settings};
pub mod coherence;
pub mod display;
pub mod file_drop;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod ui_tree;
#[cfg(target_os = "linux")]
pub mod wayland_ei;
#[cfg(target_os = "linux")]
pub mod wayland_portal;

#[cfg(target_os = "windows")]
unsafe extern "C" {
    fn remoters_move_pointer(x: i32, y: i32) -> bool;
    fn remoters_sync_input_desktop() -> bool;
}

#[cfg(target_os = "windows")]
fn retry_with_input_desktop_sync<T, F>(mut op: F) -> Result<T>
where
    F: FnMut() -> Result<T>,
{
    match op() {
        Ok(value) => Ok(value),
        Err(first_err) => {
            if unsafe { remoters_sync_input_desktop() } {
                op()
            } else {
                Err(first_err)
            }
        }
    }
}

use remoters_core::{Button, Input, Point};
use xcap::Monitor;

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod macos_cg_input;
#[cfg(target_os = "macos")]
mod macos_mouse;
#[cfg(target_os = "macos")]
pub use macos_mouse::install_drag_handlers;
#[cfg(target_os = "macos")]
pub mod macos_power;

#[derive(Debug, Eq, PartialEq)]
enum InputInitOutcome<E, C> {
    ViewOnly,
    Enigo(E),
    MacosCg(C),
    DegradedViewOnly,
}

fn select_input_backend<E, C, FE, FC, ErrE, ErrC>(
    view_only: bool,
    try_enigo: FE,
    try_macos_cg: FC,
) -> (InputInitOutcome<E, C>, Option<String>)
where
    FE: FnOnce() -> std::result::Result<E, ErrE>,
    FC: FnOnce() -> std::result::Result<C, ErrC>,
    ErrE: std::fmt::Display,
    ErrC: std::fmt::Display,
{
    if view_only {
        return (InputInitOutcome::ViewOnly, None);
    }
    match try_enigo() {
        Ok(enigo) => (InputInitOutcome::Enigo(enigo), None),
        Err(enigo_err) => match try_macos_cg() {
            Ok(cg) => (
                InputInitOutcome::MacosCg(cg),
                Some(format!(
                    "Enigo input unavailable ({enigo_err}); using macOS CoreGraphics HID fallback input injector."
                )),
            ),
            Err(cg_err) => (
                InputInitOutcome::DegradedViewOnly,
                Some(format!(
                    "Input injection unavailable ({enigo_err}; fallback: {cg_err}); degrading session to view-only."
                )),
            ),
        },
    }
}

pub fn request_host_permissions(view_only: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    macos::request_screen_recording()?;
    #[cfg(target_os = "linux")]
    if wayland_portal::is_wayland_session() {
        return Ok(());
    }
    if !view_only {
        #[cfg(target_os = "macos")]
        {
            if let Err(err) = Enigo::new(&Settings::default()) {
                if matches!(err, enigo::NewConError::NoPermission)
                    && !macos_cg_input::is_running_as_root()
                {
                    return Err(anyhow!("Could not enable keyboard and mouse input: {err}"));
                }
                match macos_cg_input::MacosCgInput::new() {
                    Ok(cg) => {
                        eprintln!(
                            "macOS input permission check: Enigo unavailable ({err}); CoreGraphics HID fallback ready (source={}).",
                            cg.source_kind()
                        );
                    }
                    Err(cg_err) => {
                        return Err(anyhow!(
                            "Could not enable keyboard and mouse input: {err} (CoreGraphics fallback unavailable: {cg_err})"
                        ));
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Enigo::new(&Settings::default())
                .map_err(|e| anyhow!("Could not enable keyboard and mouse input: {e}"))?;
        }
    }
    Ok(())
}

pub struct NativeDesktop {
    monitor: Option<Monitor>,
    bounds: (i32, i32, u32, u32),
    bounds_at: Instant,
    input: Option<Enigo>,
    #[cfg(target_os = "linux")]
    wayland: Option<std::sync::Arc<wayland_portal::WaylandPortalSession>>,
    #[cfg(target_os = "macos")]
    macos_cg_input: Option<macos_cg_input::MacosCgInput>,
    #[cfg(target_os = "macos")]
    middle_mouse: Option<macos_mouse::MiddleMouse>,
    keys: HashSet<u16>,
    buttons: HashSet<Button>,
    scroll_remainder: (i32, i32),
}

// SAFETY: `NativeDesktop` is transferred exclusively to the single dedicated `HostInputWorker`
// thread and never accessed concurrently across threads. On Windows `xcap::Monitor` wraps an
// `HMONITOR` handle (`*mut c_void`) which is process-global and thread-safe for read-only monitor
// queries alongside `SendInput`.
unsafe impl Send for NativeDesktop {}

impl NativeDesktop {
    pub fn new(view_only: bool, monitor: Monitor) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let bounds = linux::monitor_physical_bounds(&monitor)?;
        #[cfg(not(target_os = "linux"))]
        let bounds = (
            monitor.x()?,
            monitor.y()?,
            monitor.width()?,
            monitor.height()?,
        );
        let settings = Settings {
            open_prompt_to_get_permissions: false,
            ..Settings::default()
        };
        #[cfg(target_os = "macos")]
        let (input, macos_cg_input) = {
            let (outcome, note) = select_input_backend(
                view_only,
                || Enigo::new(&settings),
                macos_cg_input::MacosCgInput::new,
            );
            match outcome {
                InputInitOutcome::ViewOnly => (None, None),
                InputInitOutcome::Enigo(enigo) => (Some(enigo), None),
                InputInitOutcome::MacosCg(cg) => {
                    if let Some(msg) = note {
                        eprintln!("{msg} (source={})", cg.source_kind());
                    }
                    (None, Some(cg))
                }
                InputInitOutcome::DegradedViewOnly => {
                    if let Some(msg) = note {
                        eprintln!("Warning: {msg}");
                    }
                    (None, None)
                }
            }
        };
        #[cfg(not(target_os = "macos"))]
        let input = {
            let (outcome, note) = select_input_backend::<Enigo, (), _, _, _, _>(
                view_only,
                || Enigo::new(&settings),
                || Err("no platform fallback"),
            );
            match outcome {
                InputInitOutcome::Enigo(enigo) => Some(enigo),
                InputInitOutcome::ViewOnly => None,
                InputInitOutcome::MacosCg(()) | InputInitOutcome::DegradedViewOnly => {
                    if let Some(msg) = note {
                        eprintln!("Warning: {msg}");
                    }
                    None
                }
            }
        };
        #[cfg(target_os = "macos")]
        let middle_mouse = input.as_ref().and_then(|input| {
            match macos_mouse::MiddleMouse::new(input.get_marker_value()) {
                Ok(middle) => Some(middle),
                Err(err) => {
                    eprintln!("Warning: macOS middle-mouse helper unavailable: {err:#}");
                    None
                }
            }
        });
        Ok(Self {
            monitor: Some(monitor),
            bounds,
            bounds_at: Instant::now(),
            input,
            #[cfg(target_os = "linux")]
            wayland: None,
            #[cfg(target_os = "macos")]
            macos_cg_input,
            #[cfg(target_os = "macos")]
            middle_mouse,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            scroll_remainder: (0, 0),
        })
    }

    #[cfg(target_os = "linux")]
    pub fn new_wayland(
        view_only: bool,
        portal: std::sync::Arc<wayland_portal::WaylandPortalSession>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        // Mutter and xdg-desktop-portal expect `NotifyPointerMotionAbsolute` coordinates
        // in the logical `stream.size()` space (e.g. 1920x1080 on a 3840x2160 @ 2x display),
        // not the physical PipeWire buffer dimensions passed by `sharing.rs`.
        let (bounds_w, bounds_h) =
            resolve_wayland_pointer_dimensions(portal.dimensions(), width, height);
        Ok(Self {
            monitor: None,
            bounds: (0, 0, bounds_w, bounds_h),
            bounds_at: Instant::now(),
            input: None,
            wayland: (!view_only && portal.input_enabled()).then_some(portal),
            keys: HashSet::new(),
            buttons: HashSet::new(),
            scroll_remainder: (0, 0),
        })
    }

    fn has_input(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.wayland.is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if self.macos_cg_input.is_some() {
            return true;
        }
        self.input.is_some()
    }

    pub fn active_monitor_bounds(&mut self) -> Result<(i32, i32, u32, u32)> {
        self.monitor_bounds()
    }

    fn monitor_bounds(&mut self) -> Result<(i32, i32, u32, u32)> {
        if let Some(monitor) = &self.monitor
            && self.bounds_at.elapsed() >= Duration::from_secs(2)
        {
            #[cfg(target_os = "linux")]
            {
                self.bounds = linux::monitor_physical_bounds(monitor)?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                self.bounds = (
                    monitor.x()?,
                    monitor.y()?,
                    monitor.width()?,
                    monitor.height()?,
                );
            }
            self.bounds_at = Instant::now();
        }
        Ok(self.bounds)
    }

    fn move_pointer(&mut self, point: Point) -> Result<()> {
        if !self.has_input() {
            return Ok(());
        }
        let (origin_x, origin_y, w, h) = self.monitor_bounds()?;
        #[cfg(target_os = "linux")]
        if let Some(wayland) = &self.wayland {
            let nx = f64::from(point.x) / 65535.0;
            let ny = f64::from(point.y) / 65535.0;
            let (fallback_x, fallback_y) = map_wayland_pointer(point, w, h);
            wayland.pointer_motion_absolute(nx, ny, fallback_x, fallback_y);
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(cg) = self.macos_cg_input.as_mut() {
            let x = origin_x + map_axis(point.x, w);
            let y = origin_y + map_axis(point.y, h);
            return cg.move_mouse(x, y);
        }
        if self.input.is_some() {
            let x = origin_x + map_axis(point.x, w);
            let y = origin_y + map_axis(point.y, h);
            #[cfg(target_os = "macos")]
            if let Some(middle) = self.middle_mouse.as_mut() {
                if self.buttons.len() == 1 && self.buttons.contains(&Button::Middle) {
                    return middle.drag((x, y), &self.keys);
                }
                middle.position = (x, y);
            }
            #[cfg(target_os = "macos")]
            if let Some(input) = &mut self.input {
                input.move_mouse(x, y, Coordinate::Abs)?;
            }
            #[cfg(target_os = "windows")]
            anyhow::ensure!(
                unsafe { remoters_move_pointer(x, y) },
                "Windows rejected remote pointer movement."
            );
            #[cfg(target_os = "linux")]
            if let Some(input) = &mut self.input {
                linux::move_pointer(input, x, y)?;
            }
        }
        Ok(())
    }
}

fn map_axis(normalized: u16, pixels: u32) -> i32 {
    ((u64::from(normalized) * u64::from(pixels.saturating_sub(1)) + 32767) / 65535) as i32
}

#[cfg(any(target_os = "linux", test))]
fn resolve_wayland_pointer_dimensions(
    portal_dimensions: Option<(u32, u32)>,
    fallback_width: u32,
    fallback_height: u32,
) -> (u32, u32) {
    match portal_dimensions {
        Some((w, h)) if w >= 2 && h >= 2 => (w, h),
        _ => (fallback_width.max(2), fallback_height.max(2)),
    }
}

#[cfg(any(target_os = "linux", test))]
fn map_wayland_pointer(point: Point, width: u32, height: u32) -> (f64, f64) {
    let x = (f64::from(point.x) / 65535.0) * f64::from(width.saturating_sub(1));
    let y = (f64::from(point.y) / 65535.0) * f64::from(height.saturating_sub(1));
    (x, y)
}

impl NativeDesktop {
    pub fn input(&mut self, event: Input) -> Result<()> {
        match event {
            Input::Move(at) => self.move_pointer(at)?,
            Input::Button { at, button, down } => {
                self.move_pointer(at)?;
                if self.has_input() && down != self.buttons.contains(&button) {
                    self.button(button, down)?;
                    if down {
                        self.buttons.insert(button);
                    } else {
                        self.buttons.remove(&button);
                    }
                }
            }
            Input::Key { code, down } => {
                #[cfg(target_os = "linux")]
                if let Some(wayland) = &self.wayland {
                    if down {
                        if wayland.keyboard_vk(code, true) {
                            self.keys.insert(code);
                        }
                    } else if self.keys.contains(&code) {
                        wayland.keyboard_vk(code, false);
                        self.keys.remove(&code);
                    }
                    return Ok(());
                }
                #[cfg(target_os = "macos")]
                if let Some(cg) = self.macos_cg_input.as_mut() {
                    if down {
                        if cg.key_vk(code, true)? {
                            self.keys.insert(code);
                        }
                    } else if self.keys.contains(&code) {
                        cg.key_vk(code, false)?;
                        self.keys.remove(&code);
                    }
                    return Ok(());
                }
                if let Some(input) = self.input.as_mut() {
                    if down {
                        if native_key(input, code, Direction::Press)? {
                            self.keys.insert(code);
                        }
                    } else if !down && self.keys.contains(&code) {
                        native_key(input, code, Direction::Release)?;
                        self.keys.remove(&code);
                    }
                }
            }
            Input::Scroll {
                at,
                vertical,
                horizontal,
            } => {
                self.move_pointer(at)?;
                #[cfg(target_os = "linux")]
                if let Some(wayland) = &self.wayland {
                    self.scroll_remainder.0 -= i32::from(vertical);
                    self.scroll_remainder.1 += i32::from(horizontal);
                    let (vertical, horizontal) = self.scroll_remainder;
                    self.scroll_remainder = (vertical % 120, horizontal % 120);
                    wayland.pointer_scroll_discrete(vertical / 120, horizontal / 120);
                    return Ok(());
                }
                #[cfg(target_os = "macos")]
                if let Some(cg) = self.macos_cg_input.as_mut() {
                    self.scroll_remainder.0 -= i32::from(vertical);
                    self.scroll_remainder.1 += i32::from(horizontal);
                    let (vertical, horizontal) = self.scroll_remainder;
                    self.scroll_remainder = (vertical % 120, horizontal % 120);
                    if vertical.abs() >= 120 {
                        cg.scroll(vertical / 120, false)?;
                    }
                    if horizontal.abs() >= 120 {
                        cg.scroll(horizontal / 120, true)?;
                    }
                    return Ok(());
                }
                if let Some(input) = self.input.as_mut() {
                    self.scroll_remainder.0 -= i32::from(vertical);
                    self.scroll_remainder.1 += i32::from(horizontal);
                    let (vertical, horizontal) = self.scroll_remainder;
                    self.scroll_remainder = (vertical % 120, horizontal % 120);
                    if vertical.abs() >= 120 {
                        #[cfg(target_os = "windows")]
                        retry_with_input_desktop_sync(|| {
                            Ok(input.scroll(vertical / 120, Axis::Vertical)?)
                        })?;
                        #[cfg(not(target_os = "windows"))]
                        input.scroll(vertical / 120, Axis::Vertical)?;
                    }
                    if horizontal.abs() >= 120 {
                        #[cfg(target_os = "windows")]
                        retry_with_input_desktop_sync(|| {
                            Ok(input.scroll(horizontal / 120, Axis::Horizontal)?)
                        })?;
                        #[cfg(not(target_os = "windows"))]
                        input.scroll(horizontal / 120, Axis::Horizontal)?;
                    }
                }
            }
            Input::Release => self.release(),
            Input::Gamepad(_) => {}
        }
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(wayland) = &self.wayland {
            wayland.pointer_button(button, down);
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Some(cg) = self.macos_cg_input.as_mut() {
            return cg.button(button.into(), down);
        }
        #[cfg(target_os = "macos")]
        if button == Button::Middle
            && let Some(middle) = self.middle_mouse.as_ref()
        {
            return middle.button(down, &self.keys);
        }
        if let Some(input) = self.input.as_mut() {
            let direction = if down {
                Direction::Press
            } else {
                Direction::Release
            };
            #[cfg(target_os = "windows")]
            retry_with_input_desktop_sync(|| Ok(input.button(native_button(button), direction)?))?;
            #[cfg(not(target_os = "windows"))]
            input.button(native_button(button), direction)?;
        }
        Ok(())
    }

    fn release(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(wayland) = &self.wayland {
            for code in self.keys.drain() {
                wayland.keyboard_vk(code, false);
            }
            for button in self.buttons.drain() {
                wayland.pointer_button(button, false);
            }
            self.scroll_remainder = (0, 0);
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(cg) = self.macos_cg_input.as_mut() {
            self.keys.retain(|code| cg.key_vk(*code, false).is_err());
            self.buttons
                .retain(|button| cg.button((*button).into(), false).is_err());
            cg.clear_held_state();
            self.scroll_remainder = (0, 0);
            return;
        }
        #[cfg(target_os = "macos")]
        if self.buttons.contains(&Button::Middle) && self.button(Button::Middle, false).is_ok() {
            self.buttons.remove(&Button::Middle);
        }
        if let Some(input) = self.input.as_mut() {
            self.keys
                .retain(|code| native_key(input, *code, Direction::Release).is_err());
            self.buttons.retain(|button| {
                input
                    .button(native_button(*button), Direction::Release)
                    .is_err()
            });
        }
        self.scroll_remainder = (0, 0);
    }
}

impl Drop for NativeDesktop {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn primary_monitor() -> Result<Monitor> {
    let mut monitors = Monitor::all()?;
    if let Some(pos) = monitors
        .iter()
        .position(|monitor| monitor.is_primary().unwrap_or(false))
    {
        return Ok(monitors.swap_remove(pos));
    }
    monitors
        .into_iter()
        .next()
        .context("No primary display was found.")
}

fn native_button(button: Button) -> enigo::Button {
    match button {
        Button::Left => enigo::Button::Left,
        Button::Right => enigo::Button::Right,
        Button::Middle => enigo::Button::Middle,
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct LinuxVideoSurface(pub std::sync::Arc<Vec<u8>>);

#[cfg(target_os = "linux")]
impl LinuxVideoSurface {
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        if frame_index == 0 {
            Some(self.0.as_slice())
        } else {
            None
        }
    }
}

pub struct VideoFrame {
    #[cfg(target_os = "windows")]
    pub surface: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    #[cfg(target_os = "macos")]
    pub surface: screencapturekit::cv::CVPixelBuffer,
    #[cfg(target_os = "linux")]
    pub surface: LinuxVideoSurface,
    pub width: u32,
    pub height: u32,
}

#[cfg(target_os = "windows")]
fn native_key(input: &mut Enigo, code: u16, direction: Direction) -> Result<bool> {
    retry_with_input_desktop_sync(|| {
        input.key(enigo::Key::Other(code.into()), direction)?;
        Ok(true)
    })
}

#[cfg(target_os = "linux")]
fn native_key(input: &mut Enigo, code: u16, direction: Direction) -> Result<bool> {
    linux::inject_key(input, code, direction)
}

#[cfg(target_os = "macos")]
fn native_key(input: &mut Enigo, code: u16, direction: Direction) -> Result<bool> {
    if let Some(key) = macos::scan_code(code) {
        input.raw(key, direction)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{Result, ensure};
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    pub fn request_screen_recording() -> Result<()> {
        // CoreGraphics refines these C Boolean return values to a single byte.
        let granted = unsafe { CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() };
        ensure!(
            granted,
            "Allow screen recording in System Settings, then reopen Remote.rs."
        );
        Ok(())
    }

    pub fn scan_code(code: u16) -> Option<u16> {
        super::macos_cg_input::vk_to_macos_keycode(code)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, time::Instant};

    use remoters_core::{Button, Input, Point};

    use super::{
        InputInitOutcome, NativeDesktop, map_axis, map_wayland_pointer,
        resolve_wayland_pointer_dimensions, select_input_backend,
    };

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_scan_codes_map_modifiers_and_clipboard_keys() {
        use super::macos::scan_code;
        assert_eq!(scan_code(0x5B), Some(55)); // Left Command
        assert_eq!(scan_code(0x5C), Some(54)); // Right Command
        assert_eq!(scan_code(0xA0), Some(56)); // Left Shift
        assert_eq!(scan_code(0xA2), Some(59)); // Left Control
        assert_eq!(scan_code(0xA4), Some(58)); // Left Option
        assert_eq!(scan_code(0x43), Some(8)); // C
        assert_eq!(scan_code(0x56), Some(9)); // V
    }

    #[test]
    fn native_desktop_input_fallback_selects_cg_then_degrades_to_view_only() {
        // view_only skips all input backends.
        let (outcome, note) = select_input_backend::<&str, &str, _, _, &str, &str>(
            true,
            || panic!("enigo should not be called when view_only=true"),
            || panic!("cg fallback should not be called when view_only=true"),
        );
        assert_eq!(outcome, InputInitOutcome::ViewOnly);
        assert!(note.is_none());

        // Normal desktop: Enigo succeeds, CoreGraphics fallback is never invoked.
        let (outcome, note) = select_input_backend::<&str, &str, _, _, &str, &str>(
            false,
            || Ok("enigo-ok"),
            || panic!("cg fallback should not be called when enigo succeeds"),
        );
        assert_eq!(outcome, InputInitOutcome::Enigo("enigo-ok"));
        assert!(note.is_none());

        // LoginWindow: Enigo fails with failed creating event source -> CoreGraphics fallback activates.
        let (outcome, note) = select_input_backend::<&str, &str, _, _, &str, &str>(
            false,
            || Err("no connection could be established: (failed creating event source)"),
            || Ok("cg-null-source"),
        );
        assert_eq!(outcome, InputInitOutcome::MacosCg("cg-null-source"));
        let note = note.expect("fallback note should be reported");
        assert!(note.contains("CoreGraphics HID fallback"));

        // Neither Enigo nor CoreGraphics available -> degrades gracefully to view-only instead of aborting.
        let (outcome, note) = select_input_backend::<&str, &str, _, _, &str, &str>(
            false,
            || Err("no permission"),
            || Err("cg unavailable"),
        );
        assert_eq!(outcome, InputInitOutcome::DegradedViewOnly);
        let note = note.expect("degradation warning should be reported");
        assert!(note.contains("view-only"));
    }

    #[test]
    fn degraded_view_only_native_desktop_ignores_all_inputs_without_error() {
        let mut desktop = NativeDesktop {
            monitor: None,
            bounds: (0, 0, 1920, 1080),
            bounds_at: Instant::now(),
            input: None,
            #[cfg(target_os = "linux")]
            wayland: None,
            #[cfg(target_os = "macos")]
            macos_cg_input: None,
            #[cfg(target_os = "macos")]
            middle_mouse: None,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            scroll_remainder: (0, 0),
        };
        assert!(!desktop.has_input());
        desktop
            .input(Input::Move(Point { x: 1000, y: 2000 }))
            .unwrap();
        desktop
            .input(Input::Button {
                at: Point { x: 1000, y: 2000 },
                button: Button::Left,
                down: true,
            })
            .unwrap();
        desktop
            .input(Input::Key {
                code: 0x41,
                down: true,
            })
            .unwrap();
        desktop
            .input(Input::Scroll {
                at: Point { x: 1000, y: 2000 },
                vertical: 120,
                horizontal: -120,
            })
            .unwrap();
        desktop.input(Input::Release).unwrap();
    }

    #[test]
    fn wayland_pointer_dimensions_prefer_portal_logical_stream_size() {
        // 4K physical PipeWire stream at 2.0x HiDPI scaling reports 1920x1080 logical size.
        assert_eq!(
            resolve_wayland_pointer_dimensions(Some((1920, 1080)), 3840, 2160),
            (1920, 1080)
        );
        // Fractional scaling (e.g. 2560x1440 @ 1.5x -> 1707x960) also uses portal logical size.
        assert_eq!(
            resolve_wayland_pointer_dimensions(Some((1707, 960)), 2560, 1440),
            (1707, 960)
        );
        // Falls back to physical dimensions when portal omits or zeroes stream size.
        assert_eq!(
            resolve_wayland_pointer_dimensions(None, 3840, 2160),
            (3840, 2160)
        );
        assert_eq!(
            resolve_wayland_pointer_dimensions(Some((0, 0)), 1920, 1080),
            (1920, 1080)
        );
        assert_eq!(resolve_wayland_pointer_dimensions(None, 1, 1), (2, 2));
    }

    #[test]
    fn maps_normalized_points_into_wayland_logical_bounds() {
        let (w, h) = resolve_wayland_pointer_dimensions(Some((1920, 1080)), 3840, 2160);
        assert_eq!(map_wayland_pointer(Point { x: 0, y: 0 }, w, h), (0.0, 0.0));
        assert_eq!(
            map_wayland_pointer(Point { x: 65535, y: 65535 }, w, h),
            (1919.0, 1079.0)
        );
        let (mid_x, mid_y) = map_wayland_pointer(Point { x: 32768, y: 32768 }, w, h);
        assert!((mid_x - 959.5).abs() < 0.05);
        assert!((mid_y - 539.5).abs() < 0.05);
        // Must never exceed logical bounds on 2x HiDPI displays.
        assert!(mid_x < 1920.0 && mid_y < 1080.0);
        assert_eq!(map_axis(0, 1920), 0);
        assert_eq!(map_axis(65535, 1920), 1919);
    }
}
