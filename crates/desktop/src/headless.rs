use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use remoters_core::{
    DEFAULT_PORT,
    network::discovery::{DiscoveryBeacon, HostAdvertisement, InterfaceAddress, local_hostname, random_instance_id},
};
use tokio::sync::Notify;

use crate::{
    account::{AccountRuntime, LocalSharingSnapshot},
    app::{StartupOptions, host_platform, local_interface_addresses},
    codec, i18n,
    platform::{
        self,
        display::{self, DisplaySource, VirtualResolution},
    },
    sharing::{self, HostControlMode, HostDisplayTarget, HostEvent},
};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

#[cfg(unix)]
extern "C" fn handle_posix_signal(_sig: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Installs `SIGINT` / `SIGTERM` handlers (Unix) and returns the shared shutdown flag.
pub(crate) fn install_shutdown_signal_flag() -> &'static AtomicBool {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    unsafe {
        // SIGINT = 2, SIGTERM = 15 on both macOS and Linux.
        let _ = signal(2, handle_posix_signal);
        let _ = signal(15, handle_posix_signal);
    }
    &SHUTDOWN_REQUESTED
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeadlessConfig {
    pub(crate) bind_ip: Option<Ipv4Addr>,
    pub(crate) bind_port: Option<u16>,
    pub(crate) display: Option<DisplaySource>,
    pub(crate) view_only: bool,
    pub(crate) control_mode: HostControlMode,
    pub(crate) privacy_screen: bool,
    pub(crate) invite_file: Option<PathBuf>,
    pub(crate) account_server: Option<String>,
}

impl HeadlessConfig {
    pub(crate) fn from_startup(startup: &StartupOptions) -> Self {
        Self {
            bind_ip: startup.bind_ip,
            bind_port: startup.bind_port,
            display: startup.display,
            view_only: startup.view_only,
            control_mode: startup.control_mode,
            privacy_screen: startup.privacy_screen,
            invite_file: startup.invite_file.clone(),
            account_server: startup.account_server.clone(),
        }
    }
}

pub(crate) struct RunningHeadlessHost {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    address: SocketAddrV4,
    host: Option<sharing::Host>,
    beacon: Option<DiscoveryBeacon>,
    account: AccountRuntime,
    events_thread: Option<JoinHandle<()>>,
}

impl RunningHeadlessHost {
    pub(crate) fn start(config: &HeadlessConfig) -> Result<Self> {
        let address = resolve_bind_ip(config.bind_ip);
        let port = config.bind_port.unwrap_or(DEFAULT_PORT);
        ensure!(port > 0, "Host port must be greater than zero.");

        if let Err(err) = platform::request_host_permissions(config.view_only) {
            eprintln!("Headless host permission check warning: {err:#}");
        }

        let source = config.display.unwrap_or_else(|| {
            display::display_choices()
                .into_iter()
                .next()
                .map(|c| c.source)
                .unwrap_or(DisplaySource::Primary)
        });
        let (target, display_summary) = resolve_display_target(source)?;

        let (sender, events) = channel();
        let host = sharing::Host::start(
            SocketAddrV4::new(address, port),
            config.view_only,
            config.control_mode,
            config.privacy_screen,
            target,
            move |event| {
                let _ = sender.send(event);
            },
        )?;
        let bound_address = host.address;
        let pairing_code = host.code.clone();

        if let Some(path) = config.invite_file.as_deref()
            && let Err(err) = write_invite_file(path, bound_address, &pairing_code, &display_summary)
        {
            eprintln!(
                "Could not write invite file {}: {err:#}",
                path.display()
            );
        }

        let wake = Arc::new(Notify::new());
        let account = AccountRuntime::start(config.account_server.clone(), wake);
        account.update_sharing(LocalSharingSnapshot {
            sharing: true,
            bind_address: Some(bound_address),
            pairing_code: Some(pairing_code),
            view_only: config.view_only,
            display_label: display_summary.clone(),
            suppress_heartbeat: false,
        });

        let beacon = start_discovery_beacon(address, bound_address.port(), &display_summary, config.view_only);
        let events_thread = Some(spawn_event_drain_thread(events));

        eprintln!(
            "Headless Remote.rs host listening on {} ({})",
            bound_address, display_summary
        );

        Ok(Self {
            address: bound_address,
            host: Some(host),
            beacon,
            account,
            events_thread,
        })
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn address(&self) -> SocketAddrV4 {
        self.address
    }

    pub(crate) fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.account.update_sharing(LocalSharingSnapshot::default());
        drop(self.beacon.take());
        drop(self.host.take());
        if let Some(handle) = self.events_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RunningHeadlessHost {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

pub(crate) fn run_headless_host(startup: &StartupOptions) -> Result<()> {
    let config = HeadlessConfig::from_startup(startup);
    let running = RunningHeadlessHost::start(&config)?;
    let stop_flag = install_shutdown_signal_flag();
    while !stop_flag.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(200));
    }
    eprintln!("Headless host received shutdown signal; stopping.");
    running.stop();
    Ok(())
}

fn resolve_bind_ip(explicit: Option<Ipv4Addr>) -> Ipv4Addr {
    if let Some(ip) = explicit {
        return ip;
    }
    local_interface_addresses()
        .into_iter()
        .next()
        .map(|iface| iface.ip)
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

fn resolve_display_target(source: DisplaySource) -> Result<(HostDisplayTarget, String)> {
    let t = i18n::tr();
    match source {
        DisplaySource::Primary | DisplaySource::Existing(_) => {
            #[cfg(target_os = "linux")]
            if platform::wayland_portal::is_wayland_session() {
                let (_, w, h, fps) = platform::linux::linux_primary_display_spec()
                    .unwrap_or_else(|| ("Main".to_owned(), 1920, 1080, 60));
                let format = codec::virtual_format(w, h, fps)?;
                let label =
                    i18n::fmt_main_display_size(u32::from(format.width), u32::from(format.height));
                return Ok((
                    HostDisplayTarget::Fixed {
                        display_id: 0,
                        format,
                    },
                    label,
                ));
            }
            let monitor = display::open_existing(source)?;
            let format = codec::desktop_format(&monitor, false)?;
            let display_id = monitor.id()?;
            let label = match source {
                DisplaySource::Primary => i18n::fmt_main_display_size(
                    u32::from(format.width),
                    u32::from(format.height),
                ),
                DisplaySource::Existing(_) => format!(
                    "{} · {} × {}",
                    monitor.name().unwrap_or_else(|_| t.display.into()),
                    format.width,
                    format.height
                ),
                DisplaySource::Virtual => unreachable!(),
            };
            Ok((HostDisplayTarget::Fixed { display_id, format }, label))
        }
        DisplaySource::Virtual => {
            display::virtual_display_supported()?;
            Ok((
                HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                t.virtual_display_match_viewer.to_string(),
            ))
        }
    }
}

fn start_discovery_beacon(
    address: Ipv4Addr,
    port: u16,
    display_summary: &str,
    view_only: bool,
) -> Option<DiscoveryBeacon> {
    let instance_id = random_instance_id().ok()?;
    let iface = local_interface_addresses()
        .into_iter()
        .find(|iface| iface.ip == address)
        .unwrap_or(InterfaceAddress {
            ip: address,
            broadcast: None,
        });
    DiscoveryBeacon::start(HostAdvertisement {
        instance_id,
        port,
        host_name: local_hostname(),
        platform: host_platform().to_string(),
        display_label: display_summary.to_string(),
        view_only,
        interfaces: vec![iface],
    })
    .ok()
}

fn spawn_event_drain_thread(events: Receiver<HostEvent>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("headless-host-events".into())
        .spawn(move || {
            for event in events {
                match event {
                    HostEvent::PeersChanged { peers, .. } => {
                        eprintln!("Headless host peers connected: {}", peers.len());
                    }
                    HostEvent::Finished(Err(err)) => {
                        eprintln!("Headless session error: {err:#}");
                    }
                    HostEvent::Stopped => break,
                    HostEvent::Clipboard(_)
                    | HostEvent::FileReceived(_)
                    | HostEvent::Finished(Ok(())) => {}
                }
            }
        })
        .expect("spawn headless host event thread")
}

fn write_invite_file(
    path: &Path,
    address: SocketAddrV4,
    code: &str,
    display_summary: &str,
) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let body = format!("address={address}\ncode={code}\ndisplay={display_summary}\n");
    fs::write(path, body).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}
