#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::{fs, net::Ipv4Addr, path::Path};
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
use crate::{
    headless::{HeadlessConfig, RunningHeadlessHost},
    platform::display::DisplaySource,
    sharing::HostControlMode,
};

pub const DEFAULT_SOCKET_PATH: &str = "/var/run/remoters-daemon.sock";
pub const DEFAULT_SERVICE_CONFIG_PATH: &str = "/Library/Application Support/remoters/service.json";

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceConfig {
    pub bind: Option<String>,
    pub display: Option<String>,
    pub view_only: bool,
    pub control_mode: Option<String>,
    pub privacy_screen: bool,
    pub account_server: Option<String>,
    pub invite_file: Option<String>,
    pub config_dir: Option<String>,
}

impl ServiceConfig {
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Could not read service config {}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("Could not parse service config {}", path.display()))
    }

    pub fn load_or_default(path: &Path) -> Self {
        match Self::load_from(path) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!(
                    "Using default macOS service config ({}): {err:#}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn to_headless_config(&self) -> HeadlessConfig {
        let (bind_ip, bind_port) = parse_bind_spec(self.bind.as_deref());
        let display = match self.display.as_deref().map(str::trim) {
            Some("virtual") => Some(DisplaySource::Virtual),
            Some("primary") => Some(DisplaySource::Primary),
            _ => Some(DisplaySource::Virtual),
        };
        let control_mode = match self.control_mode.as_deref().map(str::trim) {
            Some("single") | Some("single-controller") => HostControlMode::SingleController,
            _ => HostControlMode::Collaborative,
        };
        HeadlessConfig {
            bind_ip,
            bind_port,
            display,
            view_only: self.view_only,
            control_mode,
            privacy_screen: self.privacy_screen,
            invite_file: self.invite_file.as_deref().map(PathBuf::from),
            account_server: self.account_server.clone(),
        }
    }
}

#[allow(dead_code)]
fn parse_bind_spec(raw: Option<&str>) -> (Option<Ipv4Addr>, Option<u16>) {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if let Ok(addr) = value.parse::<std::net::SocketAddrV4>() {
        return (Some(*addr.ip()), Some(addr.port()));
    }
    if let Ok(ip) = value.parse::<Ipv4Addr>() {
        return (Some(ip), None);
    }
    (None, None)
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
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonToAgent {
    Start { config: ServiceConfig },
    Stop,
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
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Sender},
        },
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result};

    use super::{
        AgentHello, AgentToDaemon, ConsoleSessionView, DaemonToAgent, RegisteredAgentView,
        ServiceConfig, select_active_agent,
    };

    const POLL_INTERVAL: Duration = Duration::from_millis(350);
    const STOP_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
    const START_RETRY_INTERVAL: Duration = Duration::from_secs(2);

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
    }

    struct AgentSlot {
        tx: Sender<DaemonToAgent>,
        hello: Option<AgentHello>,
        active: bool,
        last_start_sent: Option<Instant>,
    }

    enum HandoverState {
        Idle,
        Active(u64),
        Stopping { target: u64, since: Instant },
    }

    pub fn run_daemon_loop(
        socket_path: &Path,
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
        let accept_thread = thread::Builder::new()
            .name("daemon-accept".into())
            .spawn(move || {
                let mut next_id = 1u64;
                while !accept_stop_thread.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let id = next_id;
                            next_id += 1;
                            spawn_daemon_connection(id, stream, accept_tx.clone());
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

        let mut agents: HashMap<u64, AgentSlot> = HashMap::new();
        let mut handover = HandoverState::Idle;
        let mut last_tick = Instant::now();

        while !stop.load(Ordering::Acquire) {
            while let Ok(ev) = events_rx.try_recv() {
                handle_coordinator_event(ev, &mut agents, &mut handover);
            }

            if last_tick.elapsed() >= POLL_INTERVAL {
                last_tick = Instant::now();
            }

            let console = poll_console();
            reconcile_handover(&mut agents, &mut handover, console, config_path);
            thread::sleep(Duration::from_millis(100));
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

    fn spawn_daemon_connection(
        id: u64,
        stream: UnixStream,
        events_tx: Sender<CoordinatorEvent>,
    ) {
        let Ok(read_stream) = stream.try_clone() else {
            return;
        };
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
                loop {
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
                        Err(err)
                            if matches!(
                                err.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                let _ = events_tx.send(CoordinatorEvent::Disconnected { id });
            });
    }

    fn handle_coordinator_event(
        ev: CoordinatorEvent,
        agents: &mut HashMap<u64, AgentSlot>,
        handover: &mut HandoverState,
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
                    }
                }
            }
            CoordinatorEvent::Disconnected { id } => {
                agents.remove(&id);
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
        }
    }

    fn reconcile_handover(
        agents: &mut HashMap<u64, AgentSlot>,
        handover: &mut HandoverState,
        console: ConsoleSessionView,
        config_path: &Path,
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
                } else if let Some(slot) = agents.get_mut(&cur)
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

    pub fn run_agent_loop<H>(
        socket_path: &Path,
        hello: AgentHello,
        stop: &AtomicBool,
        mut on_start: impl FnMut(&ServiceConfig) -> std::result::Result<(H, Option<String>), String>,
        mut on_stop: impl FnMut(H),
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

    fn send_json_line<T: serde::Serialize>(stream: &mut UnixStream, msg: &T) -> std::io::Result<()> {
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
pub(crate) fn run_macos_daemon(startup: &crate::app::StartupOptions) -> Result<()> {
    let socket_path = startup
        .service_socket
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH));
    let config_path = startup
        .service_config
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVICE_CONFIG_PATH));
    let stop = crate::headless::install_shutdown_signal_flag();
    unix_runtime::run_daemon_loop(
        &socket_path,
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
pub(crate) fn run_macos_agent(startup: &crate::app::StartupOptions) -> Result<()> {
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
    unix_runtime::run_agent_loop(
        &socket_path,
        hello,
        stop,
        |service_cfg| {
            let headless_cfg = service_cfg.to_headless_config();
            RunningHeadlessHost::start(&headless_cfg)
                .map(|host| {
                    let addr = host.address().to_string();
                    (host, Some(addr))
                })
                .map_err(|err| format!("{err:#}"))
        },
        |host| host.stop(),
    )
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::AgentHello;
    use super::{
        AgentSessionKind, ConsoleSessionView, RegisteredAgentView, ServiceConfig,
        parse_bind_spec, select_active_agent,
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
            (
                Some(std::net::Ipv4Addr::new(100, 64, 0, 11)),
                Some(47821)
            )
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
}
