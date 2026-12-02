#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(target_os = "macos")]
use std::fs;
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
};

#[cfg(target_os = "macos")]
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
use crate::headless::RunningHeadlessHost;
pub use crate::host_service::ServiceConfig;
use crate::host_service::{DEFAULT_MACOS_DAEMON_IPC_SOCKET, ServiceRequest, ServiceResponse};
#[cfg(unix)]
use crate::host_service::{HostServiceSnapshot, IpcEndpoint, PROTOCOL_VERSION, control_mode_str};
#[cfg(target_os = "macos")]
pub use crate::host_service::{ServiceActionResult, ServicePlatformStatus as MacosServiceStatus};

pub const DEFAULT_SOCKET_PATH: &str = "/var/run/remoters-daemon.sock";
pub const DEFAULT_IPC_SOCKET_PATH: &str = DEFAULT_MACOS_DAEMON_IPC_SOCKET;
pub const SERVICE_SUPPORT_DIR: &str = "/Library/Application Support/remoters";
pub const DEFAULT_SERVICE_CONFIG_PATH: &str = "/Library/Application Support/remoters/service.json";
pub const DEFAULT_APPLICATIONS_APP_PATH: &str = "/Applications/Remote.rs.app";
pub const DAEMON_LABEL: &str = "com.remoters.daemon";
pub const AGENT_LABEL: &str = "com.remoters.agent";
pub const DAEMON_PLIST_PATH: &str = "/Library/LaunchDaemons/com.remoters.daemon.plist";
pub const AGENT_PLIST_PATH: &str = "/Library/LaunchAgents/com.remoters.agent.plist";
pub const SERVICE_LOG_DIR: &str = "/Library/Logs/remoters";

pub fn resolve_app_bundle_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    if bundle_dir.extension().and_then(|e| e.to_str()) != Some("app") {
        return None;
    }
    Some(bundle_dir.to_path_buf())
}

pub fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

pub fn parse_launchctl_print_running(output: &str) -> bool {
    output.lines().any(|line| line.trim() == "state = running")
}

pub fn applescript_string_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn render_launchd_plist(
    label: &str,
    program_args: &[&str],
    session_types: &[&str],
    stdout_path: &str,
    stderr_path: &str,
) -> String {
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    xml.push_str("<plist version=\"1.0\">\n<dict>\n");
    xml.push_str("    <key>Label</key>\n");
    xml.push_str(&format!("    <string>{}</string>\n", xml_escape(label)));
    if !session_types.is_empty() {
        xml.push_str("    <key>LimitLoadToSessionType</key>\n    <array>\n");
        for st in session_types {
            xml.push_str(&format!("        <string>{}</string>\n", xml_escape(st)));
        }
        xml.push_str("    </array>\n");
    }
    xml.push_str("    <key>ProgramArguments</key>\n    <array>\n");
    for arg in program_args {
        xml.push_str(&format!("        <string>{}</string>\n", xml_escape(arg)));
    }
    xml.push_str("    </array>\n");
    xml.push_str("    <key>RunAtLoad</key>\n    <true/>\n");
    xml.push_str("    <key>KeepAlive</key>\n    <true/>\n");
    xml.push_str("    <key>StandardOutPath</key>\n");
    xml.push_str(&format!(
        "    <string>{}</string>\n",
        xml_escape(stdout_path)
    ));
    xml.push_str("    <key>StandardErrorPath</key>\n");
    xml.push_str(&format!(
        "    <string>{}</string>\n",
        xml_escape(stderr_path)
    ));
    xml.push_str("</dict>\n</plist>\n");
    xml
}

pub fn render_daemon_plist(binary_path: &Path, socket_path: &Path, config_path: &Path) -> String {
    let bin = binary_path.to_string_lossy();
    let sock = socket_path.to_string_lossy();
    let cfg = config_path.to_string_lossy();
    render_launchd_plist(
        DAEMON_LABEL,
        &[
            &bin,
            "--macos-daemon",
            "--service-socket",
            &sock,
            "--service-config",
            &cfg,
        ],
        &[],
        "/Library/Logs/remoters/daemon.out.log",
        "/Library/Logs/remoters/daemon.err.log",
    )
}

pub fn render_agent_plist(binary_path: &Path, socket_path: &Path, config_dir: &Path) -> String {
    let bin = binary_path.to_string_lossy();
    let sock = socket_path.to_string_lossy();
    let dir = config_dir.to_string_lossy();
    render_launchd_plist(
        AGENT_LABEL,
        &[
            &bin,
            "--macos-agent",
            "--service-socket",
            &sock,
            "--config-dir",
            &dir,
        ],
        &["Aqua", "LoginWindow"],
        "/Library/Logs/remoters/agent.out.log",
        "/Library/Logs/remoters/agent.err.log",
    )
}

#[allow(dead_code)]
fn parse_bind_spec(raw: Option<&str>) -> (Option<Ipv4Addr>, Option<u16>) {
    ServiceConfig::parse_bind_spec(raw)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentSessionKind {
    LoginWindow,
    Aqua,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentHello {
    pub session_kind: AgentSessionKind,
    pub uid: u32,
    pub pid: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentToDaemon {
    Hello(AgentHello),
    State {
        active: bool,
        address: Option<String>,
        error: Option<String>,
    },
    CommandResult {
        request_id: u64,
        response: ServiceResponse,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonToAgent {
    Start {
        config: ServiceConfig,
    },
    Stop,
    HostCommand {
        request_id: u64,
        request: ServiceRequest,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsoleSessionView {
    pub is_loginwindow: bool,
    pub console_uid: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegisteredAgentView {
    pub id: u64,
    pub session_kind: AgentSessionKind,
    pub uid: u32,
}

/// Picks the single graphical session agent allowed to own the host listening sockets.
/// Never elects two agents at once.
pub fn select_active_agent(
    console: ConsoleSessionView,
    agents: &[RegisteredAgentView],
) -> Option<u64> {
    if console.is_loginwindow {
        return agents
            .iter()
            .find(|a| a.session_kind == AgentSessionKind::LoginWindow)
            .map(|a| a.id);
    }
    if let Some(uid) = console.console_uid {
        if let Some(aqua) = agents
            .iter()
            .find(|a| a.session_kind == AgentSessionKind::Aqua && a.uid == uid)
        {
            return Some(aqua.id);
        }
    }
    agents
        .iter()
        .find(|a| a.session_kind == AgentSessionKind::LoginWindow)
        .map(|a| a.id)
        .or_else(|| {
            agents
                .iter()
                .find(|a| a.session_kind == AgentSessionKind::Aqua)
                .map(|a| a.id)
        })
}

#[cfg(unix)]
mod unix_runtime {
    use std::{
        collections::HashMap,
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Sender},
        },
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result};

    use super::{
        AgentHello, AgentToDaemon, ConsoleSessionView, DaemonToAgent, HostServiceSnapshot,
        IpcEndpoint, PROTOCOL_VERSION, RegisteredAgentView, ServiceConfig, ServiceRequest,
        ServiceResponse, control_mode_str, select_active_agent,
    };
    use crate::host_service::{
        HostServiceServer, IpcServerOptions, apply_synced_account_storage,
        load_existing_account_storage,
    };

    const POLL_INTERVAL: Duration = Duration::from_millis(350);
    const STOP_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
    const START_RETRY_INTERVAL: Duration = Duration::from_secs(2);
    const IPC_PROXY_TIMEOUT: Duration = Duration::from_secs(4);

    enum CoordinatorEvent {
        Connected {
            id: u64,
            tx: Sender<DaemonToAgent>,
        },
        Message {
            id: u64,
            msg: AgentToDaemon,
        },
        Disconnected {
            id: u64,
        },
        IpcRequest {
            request: ServiceRequest,
            reply: Sender<ServiceResponse>,
        },
    }

    struct AgentSlot {
        tx: Sender<DaemonToAgent>,
        hello: Option<AgentHello>,
        active: bool,
        last_start_sent: Option<Instant>,
    }

    struct PendingIpc {
        agent_id: u64,
        reply: Sender<ServiceResponse>,
        created_at: Instant,
    }

    enum HandoverState {
        Idle,
        Active(u64),
        Stopping { target: u64, since: Instant },
    }

    #[allow(dead_code)]
    pub fn run_daemon_loop(
        socket_path: &Path,
        config_path: &Path,
        poll_console: impl Fn() -> ConsoleSessionView,
        stop: &AtomicBool,
    ) -> Result<()> {
        run_daemon_loop_with_ipc(socket_path, None, config_path, poll_console, stop)
    }

    pub fn run_daemon_loop_with_ipc(
        socket_path: &Path,
        ipc_socket_path: Option<&Path>,
        config_path: &Path,
        poll_console: impl Fn() -> ConsoleSessionView,
        stop: &AtomicBool,
    ) -> Result<()> {
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(socket_path);
        let listener = UnixListener::bind(socket_path)
            .with_context(|| format!("Could not bind daemon socket {}", socket_path.display()))?;
        let _ = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o666));
        listener.set_nonblocking(true)?;

        let (events_tx, events_rx) = mpsc::channel::<CoordinatorEvent>();
        let accept_stop = Arc::new(AtomicBool::new(false));
        let accept_stop_thread = accept_stop.clone();
        let accept_tx = events_tx.clone();
        let accept_thread =
            thread::Builder::new()
                .name("daemon-accept".into())
                .spawn(move || {
                    let mut next_id = 1u64;
                    while !accept_stop_thread.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let id = next_id;
                                next_id += 1;
                                spawn_daemon_connection(
                                    id,
                                    stream,
                                    accept_tx.clone(),
                                    accept_stop_thread.clone(),
                                );
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(100));
                            }
                            Err(_) => {
                                thread::sleep(Duration::from_millis(100));
                            }
                        }
                    }
                })?;

        let latest_console_uid = Arc::new(Mutex::new(poll_console().console_uid));
        let ipc_endpoint_label = ipc_socket_path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ipc_server = match ipc_socket_path {
            Some(ipc_path) => {
                let uid_ref = latest_console_uid.clone();
                let ipc_tx = events_tx.clone();
                let opts = IpcServerOptions {
                    socket_mode: Some(0o666),
                    allowed_uid_provider: Some(Arc::new(move || {
                        *uid_ref
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                    })),
                    ..Default::default()
                };
                match HostServiceServer::start_with_options(
                    IpcEndpoint::UnixSocket(ipc_path.to_path_buf()),
                    opts,
                    Arc::new(move |request: ServiceRequest| {
                        let (reply_tx, reply_rx) = mpsc::channel();
                        if ipc_tx
                            .send(CoordinatorEvent::IpcRequest {
                                request,
                                reply: reply_tx,
                            })
                            .is_err()
                        {
                            return ServiceResponse::err("macOS daemon coordinator stopped", None);
                        }
                        match reply_rx.recv_timeout(IPC_PROXY_TIMEOUT) {
                            Ok(resp) => resp,
                            Err(_) => ServiceResponse::err(
                                "Timed out waiting for active macOS agent",
                                None,
                            ),
                        }
                    }),
                ) {
                    Ok(server) => Some(server),
                    Err(err) => {
                        eprintln!(
                            "Could not bind macOS daemon IPC socket {}: {err:#}",
                            ipc_path.display()
                        );
                        None
                    }
                }
            }
            None => None,
        };

        let mut agents: HashMap<u64, AgentSlot> = HashMap::new();
        let mut handover = HandoverState::Idle;
        let mut pending_ipc: HashMap<u64, PendingIpc> = HashMap::new();
        let mut next_ipc_req_id = 1u64;
        let mut sharing_paused = false;
        let mut local_shutdown = false;
        let mut last_tick = Instant::now();

        while !stop.load(Ordering::Acquire) && !local_shutdown {
            while let Ok(ev) = events_rx.try_recv() {
                handle_coordinator_event(
                    ev,
                    &mut agents,
                    &mut handover,
                    &mut pending_ipc,
                    &mut next_ipc_req_id,
                    &mut sharing_paused,
                    &mut local_shutdown,
                    config_path,
                    &ipc_endpoint_label,
                );
            }

            let expired_ids: Vec<u64> = pending_ipc
                .iter()
                .filter_map(|(&req_id, entry)| {
                    (entry.created_at.elapsed() >= IPC_PROXY_TIMEOUT).then_some(req_id)
                })
                .collect();
            for req_id in expired_ids {
                if let Some(entry) = pending_ipc.remove(&req_id) {
                    let _ = entry.reply.send(ServiceResponse::err(
                        "Active macOS agent did not respond in time",
                        Some(daemon_fallback_snapshot(config_path, &ipc_endpoint_label)),
                    ));
                }
            }

            if last_tick.elapsed() >= POLL_INTERVAL {
                last_tick = Instant::now();
            }

            let console = poll_console();
            *latest_console_uid
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = console.console_uid;
            reconcile_handover(
                &mut agents,
                &mut handover,
                console,
                config_path,
                sharing_paused,
            );
            thread::sleep(Duration::from_millis(50));
        }

        if let Some(server) = ipc_server {
            server.stop();
        }
        for slot in agents.values() {
            let _ = slot.tx.send(DaemonToAgent::Stop);
        }
        thread::sleep(Duration::from_millis(200));
        accept_stop.store(true, Ordering::Release);
        let _ = accept_thread.join();
        let _ = fs::remove_file(socket_path);
        Ok(())
    }

    fn daemon_fallback_snapshot(config_path: &Path, ipc_endpoint: &str) -> HostServiceSnapshot {
        let cfg = ServiceConfig::load_or_default(config_path);
        HostServiceSnapshot {
            protocol_version: PROTOCOL_VERSION,
            running: true,
            sharing: false,
            pairing_code: None,
            bind_addr: cfg.bind.clone(),
            lan_addresses: crate::discovery::local_interface_addresses()
                .into_iter()
                .map(|iface| iface.ip.to_string())
                .collect(),
            display_target: cfg.display.clone(),
            control_mode: control_mode_str(cfg.control_mode_enum()).to_owned(),
            view_only: cfg.view_only,
            privacy_screen: cfg.privacy_screen,
            viewer_count: 0,
            peer_addresses: Vec::new(),
            peers: Vec::new(),
            active_format: None,
            account_logged_in: false,
            account_user: None,
            account_server: cfg.account_server.clone(),
            account_error: None,
            last_error: None,
            service_pid: std::process::id(),
            ipc_endpoint: ipc_endpoint.to_owned(),
            config: cfg,
            pending_approvals: Vec::new(),
        }
    }

    pub(super) fn configure_blocking_ipc_stream(
        stream: &UnixStream,
        read_timeout: Duration,
    ) -> std::io::Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(read_timeout))
    }

    fn spawn_daemon_connection(
        id: u64,
        stream: UnixStream,
        events_tx: Sender<CoordinatorEvent>,
        stop: Arc<AtomicBool>,
    ) {
        let read_timeout = Duration::from_millis(500);
        if configure_blocking_ipc_stream(&stream, read_timeout).is_err() {
            return;
        }
        let Ok(read_stream) = stream.try_clone() else {
            return;
        };
        if configure_blocking_ipc_stream(&read_stream, read_timeout).is_err() {
            return;
        }
        let (out_tx, out_rx) = mpsc::channel::<DaemonToAgent>();
        if events_tx
            .send(CoordinatorEvent::Connected { id, tx: out_tx })
            .is_err()
        {
            return;
        }
        let _ = thread::Builder::new()
            .name(format!("daemon-writer-{id}"))
            .spawn(move || {
                let mut stream = stream;
                for msg in out_rx {
                    if send_json_line(&mut stream, &msg).is_err() {
                        break;
                    }
                }
            });
        let _ = thread::Builder::new()
            .name(format!("daemon-reader-{id}"))
            .spawn(move || {
                let mut reader = BufReader::new(read_stream);
                let mut line = String::new();
                while !stop.load(Ordering::Acquire) {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if let Ok(msg) = serde_json::from_str::<AgentToDaemon>(line.trim())
                                && events_tx
                                    .send(CoordinatorEvent::Message { id, msg })
                                    .is_err()
                            {
                                break;
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => continue,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                let _ = events_tx.send(CoordinatorEvent::Disconnected { id });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_coordinator_event(
        ev: CoordinatorEvent,
        agents: &mut HashMap<u64, AgentSlot>,
        handover: &mut HandoverState,
        pending_ipc: &mut HashMap<u64, PendingIpc>,
        next_ipc_req_id: &mut u64,
        sharing_paused: &mut bool,
        local_shutdown: &mut bool,
        config_path: &Path,
        ipc_endpoint_label: &str,
    ) {
        match ev {
            CoordinatorEvent::Connected { id, tx } => {
                agents.insert(
                    id,
                    AgentSlot {
                        tx,
                        hello: None,
                        active: false,
                        last_start_sent: None,
                    },
                );
            }
            CoordinatorEvent::Message { id, msg } => {
                if let Some(slot) = agents.get_mut(&id) {
                    match msg {
                        AgentToDaemon::Hello(hello) => {
                            slot.hello = Some(hello);
                        }
                        AgentToDaemon::State { active, error, .. } => {
                            slot.active = active;
                            if let Some(err) = error {
                                eprintln!("macOS agent {id} error: {err}");
                            }
                            if !active
                                && matches!(handover, HandoverState::Stopping { target, .. } if *target == id)
                            {
                                *handover = HandoverState::Idle;
                            }
                        }
                        AgentToDaemon::CommandResult {
                            request_id,
                            mut response,
                        } => {
                            if let Some(snap) = response.snapshot.as_mut()
                                && snap.ipc_endpoint.is_empty()
                            {
                                snap.ipc_endpoint = ipc_endpoint_label.to_owned();
                            }
                            if let Some(pending) = pending_ipc.remove(&request_id) {
                                let _ = pending.reply.send(response);
                            }
                        }
                    }
                }
            }
            CoordinatorEvent::Disconnected { id } => {
                agents.remove(&id);
                let orphaned: Vec<u64> = pending_ipc
                    .iter()
                    .filter_map(|(&req_id, entry)| (entry.agent_id == id).then_some(req_id))
                    .collect();
                for req_id in orphaned {
                    if let Some(entry) = pending_ipc.remove(&req_id) {
                        let _ = entry.reply.send(ServiceResponse::err(
                            "Active macOS agent disconnected",
                            Some(daemon_fallback_snapshot(config_path, ipc_endpoint_label)),
                        ));
                    }
                }
                match *handover {
                    HandoverState::Active(cur) if cur == id => {
                        *handover = HandoverState::Idle;
                    }
                    HandoverState::Stopping { target, .. } if target == id => {
                        *handover = HandoverState::Idle;
                    }
                    _ => {}
                }
            }
            CoordinatorEvent::IpcRequest { request, reply } => {
                match &request {
                    ServiceRequest::Shutdown => {
                        *local_shutdown = true;
                        let _ = reply.send(ServiceResponse::ok_snapshot(daemon_fallback_snapshot(
                            config_path,
                            ipc_endpoint_label,
                        )));
                        return;
                    }
                    ServiceRequest::UpdateConfig { config, .. } => {
                        let _ = config.save_to(config_path);
                    }
                    ServiceRequest::StartShare { config } => {
                        *sharing_paused = false;
                        if let Some(cfg) = config {
                            let _ = cfg.save_to(config_path);
                        }
                    }
                    ServiceRequest::StopShare => {
                        *sharing_paused = true;
                    }
                    _ => {}
                }

                if let HandoverState::Active(agent_id) = *handover
                    && let Some(slot) = agents.get(&agent_id)
                {
                    let request_id = *next_ipc_req_id;
                    *next_ipc_req_id += 1;
                    if slot
                        .tx
                        .send(DaemonToAgent::HostCommand {
                            request_id,
                            request: request.clone(),
                        })
                        .is_ok()
                    {
                        pending_ipc.insert(
                            request_id,
                            PendingIpc {
                                agent_id,
                                reply,
                                created_at: Instant::now(),
                            },
                        );
                        return;
                    }
                }

                let fallback = daemon_fallback_snapshot(config_path, ipc_endpoint_label);
                let resp = match request {
                    ServiceRequest::SyncAccount { storage } => {
                        let support_dir = config_path
                            .parent()
                            .filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or_else(|| Path::new(super::SERVICE_SUPPORT_DIR));
                        let account_path = support_dir.join("account.json");
                        let existing = load_existing_account_storage(&account_path);
                        let merged = apply_synced_account_storage(existing.as_ref(), storage);
                        match merged.save_to(&account_path) {
                            Ok(()) => {
                                if !merged.server_url.trim().is_empty() {
                                    let mut cfg = ServiceConfig::load_or_default(config_path);
                                    if cfg.account_server.as_deref()
                                        != Some(merged.server_url.as_str())
                                    {
                                        cfg.account_server = Some(merged.server_url);
                                        let _ = cfg.save_to(config_path);
                                    }
                                }
                                ServiceResponse::ok_snapshot(daemon_fallback_snapshot(
                                    config_path,
                                    ipc_endpoint_label,
                                ))
                            }
                            Err(err) => ServiceResponse::err(
                                format!("Could not save service account storage: {err:#}"),
                                Some(daemon_fallback_snapshot(config_path, ipc_endpoint_label)),
                            ),
                        }
                    }
                    ServiceRequest::GetSnapshot
                    | ServiceRequest::StopShare
                    | ServiceRequest::UpdateConfig { .. }
                    | ServiceRequest::StartShare { .. }
                    | ServiceRequest::ReloadAccount => ServiceResponse::ok_snapshot(fallback),
                    _ => ServiceResponse::err(
                        "No active macOS session agent is currently attached",
                        Some(fallback),
                    ),
                };
                let _ = reply.send(resp);
            }
        }
    }

    fn reconcile_handover(
        agents: &mut HashMap<u64, AgentSlot>,
        handover: &mut HandoverState,
        console: ConsoleSessionView,
        config_path: &Path,
        sharing_paused: bool,
    ) {
        let registered: Vec<RegisteredAgentView> = agents
            .iter()
            .filter_map(|(&id, slot)| {
                slot.hello.as_ref().map(|h| RegisteredAgentView {
                    id,
                    session_kind: h.session_kind,
                    uid: h.uid,
                })
            })
            .collect();
        let desired = select_active_agent(console, &registered);

        match *handover {
            HandoverState::Stopping { target, since } => {
                let target_stopped = agents.get(&target).is_none_or(|slot| !slot.active);
                if target_stopped || since.elapsed() >= STOP_WAIT_TIMEOUT {
                    *handover = HandoverState::Idle;
                } else {
                    return;
                }
            }
            HandoverState::Active(cur) => {
                if desired != Some(cur) {
                    if let Some(slot) = agents.get(&cur) {
                        let _ = slot.tx.send(DaemonToAgent::Stop);
                        *handover = HandoverState::Stopping {
                            target: cur,
                            since: Instant::now(),
                        };
                        return;
                    } else {
                        *handover = HandoverState::Idle;
                    }
                } else if !sharing_paused
                    && let Some(slot) = agents.get_mut(&cur)
                    && !slot.active
                    && slot
                        .last_start_sent
                        .is_none_or(|t| t.elapsed() >= START_RETRY_INTERVAL)
                {
                    let cfg = ServiceConfig::load_or_default(config_path);
                    let _ = slot.tx.send(DaemonToAgent::Start { config: cfg });
                    slot.last_start_sent = Some(Instant::now());
                }
            }
            HandoverState::Idle => {}
        }

        if matches!(*handover, HandoverState::Idle)
            && !sharing_paused
            && let Some(target_id) = desired
            && let Some(slot) = agents.get_mut(&target_id)
        {
            let cfg = ServiceConfig::load_or_default(config_path);
            if slot.tx.send(DaemonToAgent::Start { config: cfg }).is_ok() {
                slot.last_start_sent = Some(Instant::now());
                *handover = HandoverState::Active(target_id);
            }
        }
    }

    #[allow(dead_code)]
    pub fn run_agent_loop<H>(
        socket_path: &Path,
        hello: AgentHello,
        stop: &AtomicBool,
        on_start: impl FnMut(&ServiceConfig) -> std::result::Result<(H, Option<String>), String>,
        on_stop: impl FnMut(H),
    ) -> Result<()> {
        run_agent_loop_with_commands(socket_path, hello, stop, on_start, on_stop, |_, _| {
            ServiceResponse::err("Agent command handler not configured", None)
        })
    }

    pub fn run_agent_loop_with_commands<H>(
        socket_path: &Path,
        hello: AgentHello,
        stop: &AtomicBool,
        mut on_start: impl FnMut(&ServiceConfig) -> std::result::Result<(H, Option<String>), String>,
        mut on_stop: impl FnMut(H),
        mut on_command: impl FnMut(Option<&mut H>, ServiceRequest) -> ServiceResponse,
    ) -> Result<()> {
        let mut active_host: Option<H> = None;

        while !stop.load(Ordering::Acquire) {
            let mut stream = match UnixStream::connect(socket_path) {
                Ok(s) => s,
                Err(_) => {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let Ok(reader_stream) = stream.try_clone() else {
                thread::sleep(Duration::from_millis(500));
                continue;
            };
            let _ = reader_stream.set_read_timeout(Some(Duration::from_millis(250)));
            if send_json_line(&mut stream, &AgentToDaemon::Hello(hello.clone())).is_err() {
                thread::sleep(Duration::from_millis(500));
                continue;
            }

            let mut reader = BufReader::new(reader_stream);
            let mut line = String::new();
            while !stop.load(Ordering::Acquire) {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        if let Some(host) = active_host.take() {
                            on_stop(host);
                        }
                        break;
                    }
                    Ok(_) => {
                        let Ok(cmd) = serde_json::from_str::<DaemonToAgent>(line.trim()) else {
                            continue;
                        };
                        match cmd {
                            DaemonToAgent::Start { config } => {
                                if let Some(prev) = active_host.take() {
                                    on_stop(prev);
                                }
                                match on_start(&config) {
                                    Ok((host, address)) => {
                                        active_host = Some(host);
                                        let _ = send_json_line(
                                            &mut stream,
                                            &AgentToDaemon::State {
                                                active: true,
                                                address,
                                                error: None,
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        let _ = send_json_line(
                                            &mut stream,
                                            &AgentToDaemon::State {
                                                active: false,
                                                address: None,
                                                error: Some(err),
                                            },
                                        );
                                    }
                                }
                            }
                            DaemonToAgent::Stop => {
                                if let Some(host) = active_host.take() {
                                    on_stop(host);
                                }
                                let _ = send_json_line(
                                    &mut stream,
                                    &AgentToDaemon::State {
                                        active: false,
                                        address: None,
                                        error: None,
                                    },
                                );
                            }
                            DaemonToAgent::HostCommand {
                                request_id,
                                request,
                            } => {
                                let response = on_command(active_host.as_mut(), request);
                                let _ = send_json_line(
                                    &mut stream,
                                    &AgentToDaemon::CommandResult {
                                        request_id,
                                        response,
                                    },
                                );
                            }
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => {
                        if let Some(host) = active_host.take() {
                            on_stop(host);
                        }
                        break;
                    }
                }
            }
        }

        if let Some(host) = active_host.take() {
            on_stop(host);
        }
        Ok(())
    }

    fn send_json_line<T: serde::Serialize>(
        stream: &mut UnixStream,
        msg: &T,
    ) -> std::io::Result<()> {
        let mut raw = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
        raw.push(b'\n');
        stream.write_all(&raw)?;
        stream.flush()
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn geteuid() -> u32;
}

#[cfg(target_os = "macos")]
pub fn run_macos_daemon(startup: &crate::cli::StartupOptions) -> Result<()> {
    let socket_path = startup
        .service_socket
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH));
    let ipc_socket_path = startup
        .ipc_endpoint
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_IPC_SOCKET_PATH));
    let config_path = startup
        .service_config
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVICE_CONFIG_PATH));
    let stop = crate::headless::install_shutdown_signal_flag();
    unix_runtime::run_daemon_loop_with_ipc(
        &socket_path,
        Some(&ipc_socket_path),
        &config_path,
        || {
            let state = crate::platform::macos_power::query_console_session();
            ConsoleSessionView {
                is_loginwindow: state.is_loginwindow,
                console_uid: state.console_uid,
            }
        },
        stop,
    )
}

#[cfg(target_os = "macos")]
pub fn run_macos_agent(startup: &crate::cli::StartupOptions) -> Result<()> {
    let socket_path = startup
        .service_socket
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH));
    let uid = unsafe { geteuid() };
    let hello = AgentHello {
        session_kind: if uid == 0 {
            AgentSessionKind::LoginWindow
        } else {
            AgentSessionKind::Aqua
        },
        uid,
        pid: std::process::id(),
    };
    let stop = crate::headless::install_shutdown_signal_flag();
    unix_runtime::run_agent_loop_with_commands(
        &socket_path,
        hello,
        stop,
        |service_cfg| {
            RunningHeadlessHost::start_managed(service_cfg.clone(), None, None, true)
                .map(|host| {
                    let addr = host.address().map(|a| a.to_string());
                    (host, addr)
                })
                .map_err(|err| format!("{err:#}"))
        },
        |host| host.stop(),
        |active_host, request| match active_host {
            Some(host) => host.handle_request(request),
            None => ServiceResponse::err("macOS agent host is not active", None),
        },
    )
}

#[cfg(target_os = "macos")]
fn launchctl_service_is_running(target: &str) -> bool {
    let Ok(output) = std::process::Command::new("/bin/launchctl")
        .args(["print", target])
        .output()
    else {
        return false;
    };
    output.status.success()
        && parse_launchctl_print_running(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
pub fn query_service_status() -> MacosServiceStatus {
    if !Path::new(DAEMON_PLIST_PATH).exists() || !Path::new(AGENT_PLIST_PATH).exists() {
        return MacosServiceStatus::NotInstalled;
    }
    let daemon_running = launchctl_service_is_running(&format!("system/{DAEMON_LABEL}"));
    let agent_running =
        launchctl_service_is_running(&format!("gui/{}/{AGENT_LABEL}", unsafe { geteuid() }));
    MacosServiceStatus::Installed {
        running: daemon_running && agent_running,
    }
}

#[cfg(target_os = "macos")]
fn ensure_log_file_writable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("Could not prepare log file {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o664))?;
    let path_str = path.to_string_lossy().into_owned();
    run_command_checked("/usr/sbin/chown", &["root:staff", &path_str])?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn run_command_checked(program: &str, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Failed to execute {program}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        anyhow::bail!(
            "{} {} failed ({}): {}",
            program,
            args.join(" "),
            output.status,
            detail
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn launchctl_bootout_wait(target: &str) {
    let _ = std::process::Command::new("/bin/launchctl")
        .args(["bootout", target])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    for _ in 0..10 {
        let loaded = std::process::Command::new("/bin/launchctl")
            .args(["print", target])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !loaded {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(target_os = "macos")]
fn write_file_atomic_mode(path: &Path, content: &[u8], owner: &str, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Could not create directory {}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content)
        .with_context(|| format!("Could not write temporary file {}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))
        .with_context(|| format!("Could not set permissions on {}", tmp.display()))?;
    let tmp_str = tmp.to_string_lossy().into_owned();
    run_command_checked("/usr/sbin/chown", &[owner, &tmp_str])?;
    fs::rename(&tmp, path)
        .with_context(|| format!("Could not move {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn resolve_target_user_info(explicit_user: Option<&str>) -> Result<(String, u32, PathBuf)> {
    let username = match explicit_user.map(str::trim).filter(|u| !u.is_empty()) {
        Some(user) => user.to_owned(),
        None => {
            let console_user = run_command_checked("/usr/bin/stat", &["-f", "%Su", "/dev/console"])
                .unwrap_or_default();
            if !console_user.is_empty() && console_user != "root" && console_user != "loginwindow" {
                console_user
            } else if let Ok(sudo_user) = std::env::var("SUDO_USER")
                && !sudo_user.trim().is_empty()
                && sudo_user.trim() != "root"
            {
                sudo_user.trim().to_owned()
            } else {
                anyhow::bail!("Could not determine macOS user account; pass --user <username>");
            }
        }
    };
    let uid_raw = run_command_checked("/usr/bin/id", &["-u", &username])?;
    let uid: u32 = uid_raw
        .trim()
        .parse()
        .with_context(|| format!("Invalid uid {uid_raw:?} for user {username}"))?;
    let user_record = format!("/Users/{username}");
    let dscl_out = run_command_checked(
        "/usr/bin/dscl",
        &[".", "-read", &user_record, "NFSHomeDirectory"],
    )?;
    let home = dscl_out
        .lines()
        .find_map(|line| line.split_once(':').map(|(_, value)| value.trim()))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .with_context(|| format!("Could not resolve home directory for user {username}"))?;
    Ok((username, uid, home))
}

#[cfg(target_os = "macos")]
fn install_app_bundle_to_applications(source_app: &Path) -> Result<()> {
    let source_bin = source_app.join("Contents/MacOS/remoters");
    if !source_bin.is_file() {
        anyhow::bail!(
            "Source app bundle {} is missing Contents/MacOS/remoters",
            source_app.display()
        );
    }
    let target_app = Path::new(DEFAULT_APPLICATIONS_APP_PATH);
    let same_bundle = match (fs::canonicalize(source_app), fs::canonicalize(target_app)) {
        (Ok(src), Ok(dst)) => src == dst,
        _ => source_app == target_app,
    };
    if same_bundle {
        return Ok(());
    }

    let staging = Path::new("/Applications/Remote.rs.app.staging");
    if staging.exists() {
        fs::remove_dir_all(staging)
            .with_context(|| format!("Could not clean staging bundle {}", staging.display()))?;
    }
    let src_str = source_app.to_string_lossy().into_owned();
    let staging_str = staging.to_string_lossy().into_owned();
    if let Err(err) = run_command_checked("/usr/bin/ditto", &[&src_str, &staging_str]) {
        let _ = fs::remove_dir_all(staging);
        return Err(err);
    }
    if target_app.exists() {
        fs::remove_dir_all(target_app)
            .with_context(|| format!("Could not replace {}", target_app.display()))?;
    }
    fs::rename(staging, target_app).with_context(|| {
        format!(
            "Could not move {} to {}",
            staging.display(),
            target_app.display()
        )
    })?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn run_macos_install_service(startup: &crate::cli::StartupOptions) -> Result<()> {
    if unsafe { geteuid() } != 0 {
        anyhow::bail!("--macos-install-service requires root privileges");
    }

    let source_app = startup
        .source_app
        .clone()
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| resolve_app_bundle_from_exe(&exe))
        })
        .or_else(|| {
            let default = PathBuf::from(DEFAULT_APPLICATIONS_APP_PATH);
            default.exists().then_some(default)
        })
        .context("Could not locate Remote.rs.app bundle; pass --source-app <path>")?;

    let (_, target_uid, target_home) = resolve_target_user_info(startup.service_user.as_deref())?;

    // Stop legacy user LaunchAgent and existing system service before swapping the app bundle.
    launchctl_bootout_wait(&format!("gui/{target_uid}/com.remoters.host"));
    let legacy_plist = target_home.join("Library/LaunchAgents/com.remoters.host.plist");
    if legacy_plist.exists() {
        let _ = fs::remove_file(&legacy_plist);
    }
    launchctl_bootout_wait(&format!("gui/{target_uid}/{AGENT_LABEL}"));
    launchctl_bootout_wait(&format!("loginwindow/{AGENT_LABEL}"));
    launchctl_bootout_wait("system/com.remoters.host");
    launchctl_bootout_wait(&format!("system/{DAEMON_LABEL}"));

    install_app_bundle_to_applications(&source_app)?;

    let support_dir = Path::new(SERVICE_SUPPORT_DIR);
    let log_dir = Path::new(SERVICE_LOG_DIR);
    fs::create_dir_all(support_dir)?;
    fs::create_dir_all(log_dir)?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(support_dir, fs::Permissions::from_mode(0o770))?;
        fs::set_permissions(log_dir, fs::Permissions::from_mode(0o775))?;
    }
    run_command_checked("/usr/sbin/chown", &["root:staff", SERVICE_SUPPORT_DIR])?;
    run_command_checked("/usr/sbin/chown", &["root:staff", SERVICE_LOG_DIR])?;
    for log_name in ["agent.out.log", "agent.err.log"] {
        ensure_log_file_writable(&log_dir.join(log_name))?;
    }

    let target_config_path = Path::new(DEFAULT_SERVICE_CONFIG_PATH);
    let mut cfg = match startup.service_config.as_deref() {
        Some(path) if path != target_config_path && path.exists() => {
            ServiceConfig::load_from(path)?
        }
        _ if target_config_path.exists() => ServiceConfig::load_from(target_config_path)?,
        _ => ServiceConfig::default(),
    };
    if cfg
        .config_dir
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        cfg.config_dir = Some(SERVICE_SUPPORT_DIR.to_owned());
    }
    let cfg_json = serde_json::to_vec_pretty(&cfg)?;
    write_file_atomic_mode(target_config_path, &cfg_json, "root:staff", 0o644)?;

    let target_account_json = support_dir.join("account.json");
    let user_account_json = target_home.join("Library/Application Support/remoters/account.json");
    let existing_account = crate::host_service::load_existing_account_storage(&target_account_json);
    let user_account = crate::host_service::load_existing_account_storage(&user_account_json);
    if let Some(user_account) = user_account
        && let Some(merged) = crate::host_service::merge_migrated_account_storage(
            existing_account.as_ref(),
            &user_account,
        )
    {
        let raw = serde_json::to_vec_pretty(&merged)?;
        write_file_atomic_mode(&target_account_json, &raw, "root:staff", 0o660)?;
    } else if !target_account_json.exists() && user_account_json.is_file() {
        let raw = fs::read(&user_account_json).with_context(|| {
            format!(
                "Could not migrate user account file {}",
                user_account_json.display()
            )
        })?;
        write_file_atomic_mode(&target_account_json, &raw, "root:staff", 0o660)?;
    } else if target_account_json.exists() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target_account_json, fs::Permissions::from_mode(0o660))?;
        let acct_str = target_account_json.to_string_lossy().into_owned();
        run_command_checked("/usr/sbin/chown", &["root:staff", &acct_str])?;
    }

    let socket_path = startup
        .service_socket
        .as_deref()
        .unwrap_or_else(|| Path::new(DEFAULT_SOCKET_PATH));
    let installed_bin = Path::new(DEFAULT_APPLICATIONS_APP_PATH).join("Contents/MacOS/remoters");
    let daemon_plist = render_daemon_plist(&installed_bin, socket_path, target_config_path);
    let agent_plist = render_agent_plist(&installed_bin, socket_path, support_dir);

    write_file_atomic_mode(
        Path::new(DAEMON_PLIST_PATH),
        daemon_plist.as_bytes(),
        "root:wheel",
        0o644,
    )?;
    write_file_atomic_mode(
        Path::new(AGENT_PLIST_PATH),
        agent_plist.as_bytes(),
        "root:wheel",
        0o644,
    )?;

    run_command_checked(
        "/bin/launchctl",
        &["bootstrap", "system", DAEMON_PLIST_PATH],
    )?;
    let _ = run_command_checked(
        "/bin/launchctl",
        &["kickstart", "-k", &format!("system/{DAEMON_LABEL}")],
    );

    let console = crate::platform::macos_power::query_console_session();
    if !console.is_loginwindow && console.console_uid == Some(target_uid) {
        let domain = format!("gui/{target_uid}");
        run_command_checked("/bin/launchctl", &["bootstrap", &domain, AGENT_PLIST_PATH])?;
        let _ = run_command_checked(
            "/bin/launchctl",
            &["kickstart", "-k", &format!("{domain}/{AGENT_LABEL}")],
        );
    } else if console.is_loginwindow {
        run_command_checked(
            "/bin/launchctl",
            &["bootstrap", "loginwindow", AGENT_PLIST_PATH],
        )?;
        let _ = run_command_checked(
            "/bin/launchctl",
            &["kickstart", "-k", &format!("loginwindow/{AGENT_LABEL}")],
        );
    }

    Ok(())
}

#[cfg(target_os = "macos")]
pub fn run_macos_uninstall_service(startup: &crate::cli::StartupOptions) -> Result<()> {
    if unsafe { geteuid() } != 0 {
        anyhow::bail!("--macos-uninstall-service requires root privileges");
    }

    if let Ok((_, uid, _)) = resolve_target_user_info(startup.service_user.as_deref()) {
        launchctl_bootout_wait(&format!("gui/{uid}/{AGENT_LABEL}"));
    }
    launchctl_bootout_wait(&format!("loginwindow/{AGENT_LABEL}"));
    launchctl_bootout_wait(&format!("system/{DAEMON_LABEL}"));

    for path in [
        Path::new(DAEMON_PLIST_PATH),
        Path::new(AGENT_PLIST_PATH),
        Path::new(DEFAULT_SOCKET_PATH),
        Path::new(DEFAULT_IPC_SOCKET_PATH),
    ] {
        if let Err(err) = fs::remove_file(path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(err).with_context(|| format!("Could not remove {}", path.display()));
        }
    }

    Ok(())
}

#[cfg(target_os = "macos")]
fn run_admin_shell_script(shell_cmd: &str) -> std::result::Result<(), (String, bool)> {
    let script = format!(
        "do shell script {} with administrator privileges",
        applescript_string_literal(shell_cmd)
    );
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", &script])
        .output()
        .map_err(|err| {
            (
                format!("Failed to launch macOS authorization prompt: {err}"),
                false,
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let cancelled = stderr.contains("User canceled") || stderr.contains("(-128)");
    let message = if cancelled {
        "Authorization cancelled".to_owned()
    } else if stderr.is_empty() {
        format!("Authorization failed ({})", output.status)
    } else {
        stderr
    };
    Err((message, cancelled))
}

#[cfg(target_os = "macos")]
fn current_macos_username() -> Option<String> {
    if let Ok(user) = std::env::var("USER")
        && !user.trim().is_empty()
    {
        return Some(user);
    }
    std::process::Command::new("/usr/bin/id")
        .arg("-un")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|user| !user.is_empty())
}

#[cfg(target_os = "macos")]
pub fn install_service_with_admin_prompt(config: &ServiceConfig) -> ServiceActionResult {
    let source_app = std::env::current_exe()
        .ok()
        .and_then(|exe| resolve_app_bundle_from_exe(&exe))
        .or_else(|| {
            let fallback = PathBuf::from(DEFAULT_APPLICATIONS_APP_PATH);
            fallback
                .join("Contents/MacOS/remoters")
                .is_file()
                .then_some(fallback)
        });
    let Some(source_app) = source_app else {
        return ServiceActionResult {
            install: true,
            status: query_service_status(),
            outcome: Err(
                "Launch Remote.rs from Remote.rs.app (or copy Remote.rs.app into /Applications first)."
                    .to_owned(),
            ),
            cancelled: false,
        };
    };

    let helper_bin = source_app.join("Contents/MacOS/remoters");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_cfg = std::env::temp_dir().join(format!(
        "remoters-service-{}-{nanos}.json",
        std::process::id()
    ));
    let raw_json = match serde_json::to_vec_pretty(config) {
        Ok(bytes) => bytes,
        Err(err) => {
            return ServiceActionResult {
                install: true,
                status: query_service_status(),
                outcome: Err(format!("Could not serialize service config: {err}")),
                cancelled: false,
            };
        }
    };
    if let Err(err) = fs::write(&temp_cfg, &raw_json) {
        return ServiceActionResult {
            install: true,
            status: query_service_status(),
            outcome: Err(format!("Could not stage temporary service config: {err}")),
            cancelled: false,
        };
    }

    let mut args = vec![
        shell_single_quote(&helper_bin.to_string_lossy()),
        "--macos-install-service".to_owned(),
        "--source-app".to_owned(),
        shell_single_quote(&source_app.to_string_lossy()),
        "--service-config".to_owned(),
        shell_single_quote(&temp_cfg.to_string_lossy()),
    ];
    if let Some(user) = current_macos_username() {
        args.push("--user".to_owned());
        args.push(shell_single_quote(&user));
    }
    let shell_cmd = args.join(" ");
    let result = run_admin_shell_script(&shell_cmd);
    let _ = fs::remove_file(&temp_cfg);

    let (outcome, cancelled) = match result {
        Ok(()) => (Ok(()), false),
        Err((msg, cancelled)) => (Err(msg), cancelled),
    };
    ServiceActionResult {
        install: true,
        status: query_service_status(),
        outcome,
        cancelled,
    }
}

#[cfg(target_os = "macos")]
pub fn uninstall_service_with_admin_prompt() -> ServiceActionResult {
    let installed_bin = Path::new(DEFAULT_APPLICATIONS_APP_PATH).join("Contents/MacOS/remoters");
    let helper_bin = if installed_bin.is_file() {
        Ok(installed_bin)
    } else {
        std::env::current_exe()
    };
    let Ok(helper_bin) = helper_bin else {
        return ServiceActionResult {
            install: false,
            status: query_service_status(),
            outcome: Err("Could not locate Remote.rs executable".to_owned()),
            cancelled: false,
        };
    };

    let mut args = vec![
        shell_single_quote(&helper_bin.to_string_lossy()),
        "--macos-uninstall-service".to_owned(),
    ];
    if let Some(user) = current_macos_username() {
        args.push("--user".to_owned());
        args.push(shell_single_quote(&user));
    }
    let shell_cmd = args.join(" ");
    let (outcome, cancelled) = match run_admin_shell_script(&shell_cmd) {
        Ok(()) => (Ok(()), false),
        Err((msg, cancelled)) => (Err(msg), cancelled),
    };
    ServiceActionResult {
        install: false,
        status: query_service_status(),
        outcome,
        cancelled,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::AgentHello;

    use super::{
        AgentSessionKind, ConsoleSessionView, RegisteredAgentView, ServiceConfig,
        applescript_string_literal, parse_bind_spec, render_agent_plist, render_daemon_plist,
        resolve_app_bundle_from_exe, select_active_agent, shell_single_quote,
    };

    #[test]
    fn select_active_agent_transitions_cleanly_across_login_and_user_switch() {
        let agents = vec![
            RegisteredAgentView {
                id: 1,
                session_kind: AgentSessionKind::LoginWindow,
                uid: 0,
            },
            RegisteredAgentView {
                id: 2,
                session_kind: AgentSessionKind::Aqua,
                uid: 501,
            },
            RegisteredAgentView {
                id: 3,
                session_kind: AgentSessionKind::Aqua,
                uid: 502,
            },
        ];

        assert_eq!(
            select_active_agent(
                ConsoleSessionView {
                    is_loginwindow: true,
                    console_uid: None,
                },
                &agents
            ),
            Some(1)
        );
        assert_eq!(
            select_active_agent(
                ConsoleSessionView {
                    is_loginwindow: false,
                    console_uid: Some(501),
                },
                &agents
            ),
            Some(2)
        );
        assert_eq!(
            select_active_agent(
                ConsoleSessionView {
                    is_loginwindow: false,
                    console_uid: Some(502),
                },
                &agents
            ),
            Some(3)
        );
        // Falls back to LoginWindow agent when console UID's Aqua agent has not registered yet.
        assert_eq!(
            select_active_agent(
                ConsoleSessionView {
                    is_loginwindow: false,
                    console_uid: Some(503),
                },
                &agents
            ),
            Some(1)
        );
        assert_eq!(
            select_active_agent(
                ConsoleSessionView {
                    is_loginwindow: false,
                    console_uid: Some(501),
                },
                &[]
            ),
            None
        );
    }

    #[test]
    fn service_config_parses_json_and_bind_spec() {
        let json = r#"{
            "bind": "100.64.0.11:47821",
            "display": "virtual",
            "view_only": true,
            "control_mode": "single",
            "privacy_screen": true,
            "account_server": "http://100.64.0.10:8787"
        }"#;
        let cfg: ServiceConfig = serde_json::from_str(json).unwrap();
        assert_eq!(
            parse_bind_spec(cfg.bind.as_deref()),
            (Some(std::net::Ipv4Addr::new(100, 64, 0, 11)), Some(47821))
        );
        assert!(cfg.view_only);
        assert!(cfg.privacy_screen);
        assert_eq!(
            cfg.account_server.as_deref(),
            Some("http://100.64.0.10:8787")
        );
    }

    #[cfg(unix)]
    #[test]
    fn daemon_and_agents_hand_off_exclusively_over_unix_socket() {
        use std::{
            path::PathBuf,
            sync::{
                Arc, Mutex,
                atomic::{AtomicBool, AtomicUsize, Ordering},
            },
            thread,
            time::Duration,
        };

        let unique = format!(
            "remoters-svc-test-{}-{:?}",
            std::process::id(),
            thread::current().id()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("daemon.sock");
        let cfg_path = dir.join("service.json");
        std::fs::write(&cfg_path, r#"{"bind":"127.0.0.1:47821"}"#).unwrap();

        let console = Arc::new(Mutex::new(ConsoleSessionView {
            is_loginwindow: true,
            console_uid: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let active_count = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::<(&'static str, bool)>::new()));

        let daemon_sock = sock.clone();
        let daemon_cfg = cfg_path.clone();
        let daemon_console = console.clone();
        let daemon_stop = stop.clone();
        let daemon_thread = thread::spawn(move || {
            super::unix_runtime::run_daemon_loop(
                &daemon_sock,
                &daemon_cfg,
                || *daemon_console.lock().unwrap(),
                &daemon_stop,
            )
            .unwrap();
        });

        let wait_sock = &sock;
        for _ in 0..40 {
            if wait_sock.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let spawn_mock_agent = |kind: AgentSessionKind, uid: u32, label: &'static str| {
            let s = sock.clone();
            let st = stop.clone();
            let ac = active_count.clone();
            let mc = max_concurrent.clone();
            let lg = log.clone();
            thread::spawn(move || {
                super::unix_runtime::run_agent_loop(
                    &s,
                    AgentHello {
                        session_kind: kind,
                        uid,
                        pid: std::process::id(),
                    },
                    &st,
                    |_| {
                        let prev = ac.fetch_add(1, Ordering::SeqCst);
                        mc.fetch_max(prev + 1, Ordering::SeqCst);
                        lg.lock().unwrap().push((label, true));
                        Ok(((), Some("127.0.0.1:47821".into())))
                    },
                    |_| {
                        ac.fetch_sub(1, Ordering::SeqCst);
                        lg.lock().unwrap().push((label, false));
                    },
                )
                .unwrap();
            })
        };

        let lw = spawn_mock_agent(AgentSessionKind::LoginWindow, 0, "lw");
        for _ in 0..40 {
            if log.lock().unwrap().contains(&("lw", true)) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(log.lock().unwrap().contains(&("lw", true)));

        let aqua = spawn_mock_agent(AgentSessionKind::Aqua, 501, "aqua");
        thread::sleep(Duration::from_millis(200));
        *console.lock().unwrap() = ConsoleSessionView {
            is_loginwindow: false,
            console_uid: Some(501),
        };
        for _ in 0..40 {
            if log.lock().unwrap().contains(&("aqua", true)) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(log.lock().unwrap().contains(&("lw", false)));
        assert!(log.lock().unwrap().contains(&("aqua", true)));
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

        stop.store(true, Ordering::Release);
        lw.join().unwrap();
        aqua.join().unwrap();
        daemon_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&PathBuf::from(&dir));
    }

    #[test]
    fn resolve_bundle_and_quoting_and_plist_rendering_handle_spaces() {
        use std::path::{Path, PathBuf};

        assert_eq!(
            resolve_app_bundle_from_exe(Path::new(
                "/Users/alice/My Apps/Remote.rs.app/Contents/MacOS/remoters"
            )),
            Some(PathBuf::from("/Users/alice/My Apps/Remote.rs.app"))
        );
        assert_eq!(
            resolve_app_bundle_from_exe(Path::new("/usr/local/bin/remoters")),
            None
        );

        assert_eq!(
            shell_single_quote("/tmp/a's file.json"),
            "'/tmp/a'\\''s file.json'"
        );
        assert_eq!(
            applescript_string_literal(r#"echo "hi" && 'x\y'"#),
            r#""echo \"hi\" && 'x\\y'""#
        );

        let daemon_xml = render_daemon_plist(
            Path::new("/Applications/Remote.rs.app/Contents/MacOS/remoters"),
            Path::new("/var/run/remoters-daemon.sock"),
            Path::new("/Library/Application Support/remoters/service.json"),
        );
        assert!(daemon_xml.contains("<string>com.remoters.daemon</string>"));
        assert!(daemon_xml.contains("<string>--macos-daemon</string>"));
        assert!(
            daemon_xml
                .contains("<string>/Library/Application Support/remoters/service.json</string>")
        );

        let agent_xml = render_agent_plist(
            Path::new("/Applications/Remote.rs.app/Contents/MacOS/remoters"),
            Path::new("/var/run/remoters-daemon.sock"),
            Path::new("/Library/Application Support/remoters"),
        );
        assert!(agent_xml.contains("<string>com.remoters.agent</string>"));
        assert!(agent_xml.contains("<string>LoginWindow</string>"));
        assert!(agent_xml.contains("<string>--macos-agent</string>"));
        assert!(agent_xml.contains("<string>/Library/Application Support/remoters</string>"));

        assert!(super::parse_launchctl_print_running(
            "gui/501/com.remoters.agent = {\n\tstate = running\n}\n"
        ));
        assert!(!super::parse_launchctl_print_running(
            "gui/501/com.remoters.agent = {\n\tstate = spawn scheduled\n\tlast exit code = 78: EX_CONFIG\n}\n"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn accepted_socket_from_nonblocking_listener_blocks_when_reconfigured() {
        use std::{
            io::Read,
            os::unix::net::{UnixListener, UnixStream},
            time::{Duration, Instant},
        };

        let dir = format!(
            "/tmp/remoters-sock-block-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = format!("{dir}/daemon.sock");

        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let _client = UnixStream::connect(&sock_path).unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        super::unix_runtime::configure_blocking_ipc_stream(&accepted, Duration::from_millis(60))
            .unwrap();

        let mut buf = [0u8; 8];
        let started = Instant::now();
        let err = accepted.read(&mut buf).unwrap_err();
        let elapsed = started.elapsed();

        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            "unexpected read error kind: {:?}",
            err.kind()
        );
        assert!(
            elapsed >= Duration::from_millis(40),
            "accepted stream did not block as configured (elapsed={elapsed:?})"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn daemon_proxies_unified_host_service_ipc_to_active_agent() {
        use std::{
            sync::{
                Arc, Mutex,
                atomic::{AtomicBool, Ordering},
            },
            thread,
            time::Duration,
        };

        use crate::{
            host_service::{
                HostServiceClient, HostServiceSnapshot, IpcEndpoint, PROTOCOL_VERSION,
                ServiceRequest, ServiceResponse,
            },
            sharing::HostControlMode,
        };

        let dir = format!(
            "/tmp/remoters-daemon-ipc-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::create_dir_all(&dir).unwrap();
        let daemon_sock = std::path::PathBuf::from(&dir).join("daemon.sock");
        let ipc_sock = std::path::PathBuf::from(&dir).join("host-ipc.sock");
        let cfg_path = std::path::PathBuf::from(&dir).join("service.json");
        std::fs::write(
            &cfg_path,
            r#"{"bind":"127.0.0.1:47821","display":"virtual"}"#,
        )
        .unwrap();

        let uid = crate::host_service::current_effective_uid();
        let stop = Arc::new(AtomicBool::new(false));
        let daemon_stop = stop.clone();
        let d_sock = daemon_sock.clone();
        let d_ipc = ipc_sock.clone();
        let d_cfg = cfg_path.clone();
        let daemon_thread = thread::spawn(move || {
            super::unix_runtime::run_daemon_loop_with_ipc(
                &d_sock,
                Some(&d_ipc),
                &d_cfg,
                || ConsoleSessionView {
                    is_loginwindow: false,
                    console_uid: Some(uid),
                },
                &daemon_stop,
            )
            .unwrap();
        });

        for _ in 0..40 {
            if daemon_sock.exists() && ipc_sock.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        let agent_stop = stop.clone();
        let a_sock = daemon_sock.clone();
        let mock_state = Arc::new(Mutex::new((
            true,
            "ABCD-1234".to_owned(),
            false,
            "collaborative".to_owned(),
        )));
        let state_ref = mock_state.clone();
        let agent_thread = thread::spawn(move || {
            super::unix_runtime::run_agent_loop_with_commands(
                &a_sock,
                AgentHello {
                    session_kind: AgentSessionKind::Aqua,
                    uid,
                    pid: std::process::id(),
                },
                &agent_stop,
                |_| Ok(((), Some("127.0.0.1:47821".into()))),
                |_| {},
                move |_host, req| {
                    let mut st = state_ref.lock().unwrap();
                    match req {
                        ServiceRequest::StopShare => st.0 = false,
                        ServiceRequest::StartShare { .. } => st.0 = true,
                        ServiceRequest::RotatePairingCode => st.1 = "ROTATED-9".to_owned(),
                        ServiceRequest::SetPrivacyScreen { enabled } => st.2 = enabled,
                        ServiceRequest::SetControlMode { mode } => st.3 = mode,
                        _ => {}
                    }
                    ServiceResponse::ok_snapshot(HostServiceSnapshot {
                        protocol_version: PROTOCOL_VERSION,
                        running: true,
                        sharing: st.0,
                        pairing_code: Some(st.1.clone()),
                        bind_addr: Some("127.0.0.1:47821".to_owned()),
                        privacy_screen: st.2,
                        control_mode: st.3.clone(),
                        service_pid: std::process::id(),
                        ..Default::default()
                    })
                },
            )
            .unwrap();
        });

        let client = HostServiceClient::with_timeouts(
            IpcEndpoint::UnixSocket(ipc_sock.clone()),
            Duration::from_millis(500),
            Duration::from_millis(1500),
        );
        // Wait for the agent to attach and become active.
        let mut initial = None;
        for _ in 0..40 {
            if let Some(snap) = client.try_get_snapshot()
                && snap.sharing
            {
                initial = Some(snap);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let initial = initial.expect("active agent snapshot via daemon IPC");
        assert_eq!(initial.pairing_code.as_deref(), Some("ABCD-1234"));
        assert_eq!(initial.ipc_endpoint, ipc_sock.to_string_lossy());

        let rotated = client.rotate_pairing_code().unwrap();
        assert_eq!(rotated.pairing_code.as_deref(), Some("ROTATED-9"));

        let single = client
            .set_control_mode(HostControlMode::SingleController)
            .unwrap();
        assert_eq!(single.control_mode, "single");

        let priv_on = client.set_privacy_screen(true).unwrap();
        assert!(priv_on.privacy_screen);

        let stopped = client.stop_share().unwrap();
        assert!(!stopped.sharing);

        stop.store(true, Ordering::Release);
        agent_thread.join().unwrap();
        daemon_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
