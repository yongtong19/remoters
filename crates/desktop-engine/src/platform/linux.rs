//! GPUI-free Linux platform placeholder (full Linux X11/Wayland backend stays in `crates/desktop`).

use anyhow::{Result, bail};
use enigo::{Direction, Enigo};
use xcap::Monitor;

pub fn monitor_physical_bounds(monitor: &Monitor) -> Result<(i32, i32, u32, u32)> {
    Ok((
        monitor.x()?,
        monitor.y()?,
        monitor.width()?,
        monitor.height()?,
    ))
}

pub fn move_pointer(_input: &mut Enigo, _x: i32, _y: i32) -> Result<()> {
    bail!("Linux pointer injection is not wired in remoters-desktop-engine yet.")
}

pub fn inject_key(_input: &mut Enigo, _code: u16, _direction: Direction) -> Result<bool> {
    bail!("Linux key injection is not wired in remoters-desktop-engine yet.")
}

pub fn query_linux_displays() -> Result<Vec<String>> {
    Ok(Vec::new())
}

pub fn linux_primary_display_spec() -> Result<(String, u32, u32, u16)> {
    bail!("Linux display spec is not wired in remoters-desktop-engine yet.")
}
