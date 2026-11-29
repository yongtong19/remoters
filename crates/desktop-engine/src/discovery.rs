use std::sync::{Arc, Mutex};

use if_addrs::{IfAddr, get_if_addrs};
use remoters_core::network::discovery::{DiscoveredHost, DiscoveryScanner, InterfaceAddress};
use serde::Serialize;
use xcap::Monitor;

use crate::events::{EngineEventKind, EventBus};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LocalAddressInfo {
    pub ip: String,
    pub interface_name: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LocalDisplayInfo {
    pub id: String,
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub scale_factor_x100: u16,
    pub is_primary: bool,
    pub is_virtual: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DiscoveredHostDto {
    pub instance_id: u64,
    pub address: String,
    pub host_name: String,
    pub platform: String,
    pub display_label: String,
    pub view_only: bool,
}

impl From<DiscoveredHost> for DiscoveredHostDto {
    fn from(h: DiscoveredHost) -> Self {
        Self {
            instance_id: h.instance_id,
            address: h.address.to_string(),
            host_name: h.host_name,
            platform: h.platform,
            display_label: h.display_label,
            view_only: h.view_only,
        }
    }
}

pub fn local_interface_addresses() -> Vec<InterfaceAddress> {
    let Ok(ifaces) = get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IfAddr::V4(v4) = iface.addr {
            if v4.ip.is_link_local() || v4.ip.is_unspecified() {
                continue;
            }
            out.push(InterfaceAddress {
                ip: v4.ip,
                broadcast: v4.broadcast,
            });
        }
    }
    out
}

pub fn local_addresses() -> Vec<LocalAddressInfo> {
    let Ok(ifaces) = get_if_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IfAddr::V4(v4) = iface.addr {
            if v4.ip.is_link_local() || v4.ip.is_unspecified() {
                continue;
            }
            out.push(LocalAddressInfo {
                ip: v4.ip.to_string(),
                interface_name: iface.name,
            });
        }
    }
    out
}

pub fn list_local_displays() -> Vec<LocalDisplayInfo> {
    let mut out = Vec::new();
    if let Ok(monitors) = Monitor::all() {
        for monitor in monitors {
            let Ok(id) = monitor.id() else { continue };
            let name = monitor
                .name()
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Display {id}"));
            let width = monitor.width().unwrap_or(1920);
            let height = monitor.height().unwrap_or(1080);
            let scale = monitor
                .scale_factor()
                .ok()
                .filter(|s| s.is_finite() && *s >= 0.5 && *s <= 4.0)
                .map(|s| (s * 100.0).round() as u16)
                .unwrap_or(100);
            let is_primary = monitor.is_primary().unwrap_or(false);
            out.push(LocalDisplayInfo {
                id: id.to_string(),
                label: format!("{name} · {width} × {height}"),
                width,
                height,
                scale_factor_x100: scale,
                is_primary,
                is_virtual: false,
            });
        }
    }
    out.push(LocalDisplayInfo {
        id: "virtual".to_owned(),
        label: if cfg!(target_os = "windows") {
            "Virtual Display (SudoVDA)".to_owned()
        } else {
            "Virtual Display".to_owned()
        },
        width: 1920,
        height: 1080,
        scale_factor_x100: 100,
        is_primary: false,
        is_virtual: true,
    });
    out
}

/// Lazy LAN discovery controller: starts `DiscoveryScanner` only when `refresh()` is called
/// so idle startup has 0 background UDP sockets or threads.
pub struct DiscoveryController {
    scanner: Mutex<Option<DiscoveryScanner>>,
    events: Arc<EventBus>,
}

impl DiscoveryController {
    pub fn new(events: Arc<EventBus>) -> Self {
        Self {
            scanner: Mutex::new(None),
            events,
        }
    }

    pub fn refresh(&self) {
        let mut guard = self.scanner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            let interfaces = local_interface_addresses();
            if let Ok(scanner) = DiscoveryScanner::start(interfaces) {
                *guard = Some(scanner);
            }
        }
        if let Some(scanner) = guard.as_ref() {
            scanner.probe();
            let hosts: Vec<DiscoveredHostDto> =
                scanner.hosts().into_iter().map(Into::into).collect();
            self.events
                .emit_json(EngineEventKind::DiscoveryHostsUpdated, 0, &hosts);
        }
    }

    pub fn hosts(&self) -> Vec<DiscoveredHostDto> {
        let guard = self.scanner.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .as_ref()
            .map(|s| s.hosts().into_iter().map(Into::into).collect())
            .unwrap_or_default()
    }

    pub fn shutdown(&self) {
        *self.scanner.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}
