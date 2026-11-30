//! Multi-machine `herdr-core` session orchestrator, status aggregator, and attach router.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use remoters_core::{
    network::Pairing,
    session::{StreamPreference, ViewerConnectOptions, ViewerSession},
};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    runtime::Handle,
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::{
    events::{AgentOutputCallbackFn, EngineEventKind, EventBus},
    viewer::RelayFallbackParams,
    viewer_session::{RelayFallbackContext, connect_viewer_with_optional_relay},
};

use super::{
    client::{AttachCloseCallback, AttachDataCallback, HerdrFramedClient},
    host_bridge::{
        AsyncReadSend, AsyncWriteSend, HcConnectProcess, find_hc_binary, spawn_hc_connect,
    },
    protocol::{
        AgentAttachStatePayload, AgentFilePutResultPayload, AgentMachineSnapshot,
        AgentNotificationPayload, HerdrStatus, HerdrTemplate, HerdrTerminal,
        detect_status_notification,
    },
};

pub const LOCAL_MACHINE_ID: &str = "local";
const STREAM_PUMP_BUFFER: usize = 64 * 1024;
const CONNECT_BACKOFF_SECS: &[u64] = &[1, 2, 4, 8, 15, 30];

#[derive(Clone)]
struct OutputSlot {
    callback: Option<AgentOutputCallbackFn>,
    user_data: usize,
}

#[derive(Clone, Debug)]
struct RemoteConnectSpec {
    address: String,
    pairing_code: String,
    relay_fallback: Option<RelayFallbackContext>,
}

struct MachineEntry {
    machine_id: String,
    display_name: String,
    is_local: bool,
    connection_state: String,
    hc_version: Option<String>,
    error: Option<String>,
    terminals: BTreeMap<String, HerdrTerminal>,
    templates: Vec<HerdrTemplate>,
    client: Option<Arc<HerdrFramedClient>>,
    generation: u64,
    remote_spec: Option<RemoteConnectSpec>,
    stop_flag: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

struct AttachmentEntry {
    machine_id: String,
    terminal_address: String,
    channel: u32,
    automatic_input: bool,
    client: Arc<HerdrFramedClient>,
}

pub struct AgentHub {
    events: Arc<EventBus>,
    runtime: Handle,
    output_slot: Arc<Mutex<OutputSlot>>,
    machines: Arc<RwLock<BTreeMap<String, MachineEntry>>>,
    attachments: Arc<RwLock<HashMap<u64, AttachmentEntry>>>,
    next_attach_id: AtomicU64,
    next_request_id: AtomicU64,
    next_generation: AtomicU64,
    local_auto_started: AtomicBool,
    shut_down: Arc<AtomicBool>,
}

impl AgentHub {
    pub fn new(events: Arc<EventBus>, runtime: Handle) -> Arc<Self> {
        let local_name = hostname_label();
        let mut machines = BTreeMap::new();
        machines.insert(
            LOCAL_MACHINE_ID.to_owned(),
            MachineEntry {
                machine_id: LOCAL_MACHINE_ID.to_owned(),
                display_name: local_name,
                is_local: true,
                connection_state: "disconnected".to_owned(),
                hc_version: None,
                error: None,
                terminals: BTreeMap::new(),
                templates: Vec::new(),
                client: None,
                generation: 0,
                remote_spec: None,
                stop_flag: Arc::new(AtomicBool::new(false)),
                task: None,
            },
        );
        Arc::new(Self {
            events,
            runtime,
            output_slot: Arc::new(Mutex::new(OutputSlot {
                callback: None,
                user_data: 0,
            })),
            machines: Arc::new(RwLock::new(machines)),
            attachments: Arc::new(RwLock::new(HashMap::new())),
            next_attach_id: AtomicU64::new(1),
            next_request_id: AtomicU64::new(1),
            next_generation: AtomicU64::new(1),
            local_auto_started: AtomicBool::new(false),
            shut_down: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn set_output_callback(
        self: &Arc<Self>,
        callback: Option<AgentOutputCallbackFn>,
        user_data: *mut c_void,
    ) {
        {
            let mut guard = self.output_slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.callback = callback;
            guard.user_data = if callback.is_some() {
                user_data as usize
            } else {
                0
            };
        }
        if callback.is_some() && !self.local_auto_started.swap(true, Ordering::AcqRel) {
            self.start_local_machine();
        }
    }

    fn emit_raw_output(&self, attach_id: u64, bytes: &[u8]) {
        if bytes.is_empty() || self.shut_down.load(Ordering::Acquire) {
            return;
        }
        let guard = self.output_slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cb) = guard.callback {
            let ud = guard.user_data as *mut c_void;
            // SAFETY: Caller guarantees `callback` and `user_data` stay valid until unregistered or shutdown.
            unsafe {
                cb(attach_id, bytes.as_ptr(), bytes.len(), ud);
            }
        }
    }

    fn start_local_machine(self: &Arc<Self>) {
        if self.shut_down.load(Ordering::Acquire) {
            return;
        }
        if find_hc_binary().is_none() {
            if let Ok(mut map) = self.machines.write()
                && let Some(entry) = map.get_mut(LOCAL_MACHINE_ID)
            {
                entry.connection_state = "unavailable".to_owned();
                entry.error = Some("herdr-core (`hc`) is not installed on this device.".into());
            }
            self.emit_machines_snapshot();
            return;
        }

        let gen_id = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let hub = Arc::clone(self);
        let stop_clone = Arc::clone(&stop_flag);
        let task = self.runtime.spawn(async move {
            hub.run_machine_loop(LOCAL_MACHINE_ID.to_owned(), gen_id, stop_clone)
                .await;
        });

        if let Ok(mut map) = self.machines.write()
            && let Some(entry) = map.get_mut(LOCAL_MACHINE_ID)
        {
            if let Some(old) = entry.task.take() {
                entry.stop_flag.store(true, Ordering::Release);
                old.abort();
            }
            entry.generation = gen_id;
            entry.stop_flag = stop_flag;
            entry.connection_state = "connecting".to_owned();
            entry.error = None;
            entry.task = Some(task);
        }
        self.emit_machines_snapshot();
    }

    pub fn list_machines_snapshot(&self) -> Vec<AgentMachineSnapshot> {
        let Ok(map) = self.machines.read() else {
            return Vec::new();
        };
        map.values().map(build_machine_snapshot).collect()
    }

    pub fn connect_machine(
        self: &Arc<Self>,
        machine_id: String,
        display_name: String,
        address: String,
        pairing_code: String,
        relay_fallback_json: Option<String>,
    ) -> Result<()> {
        if self.shut_down.load(Ordering::Acquire) {
            bail!("Engine has already shut down.");
        }
        let id = machine_id.trim().to_owned();
        if id.is_empty() {
            bail!("machine_id cannot be empty.");
        }
        if id == LOCAL_MACHINE_ID {
            self.local_auto_started.store(true, Ordering::Release);
            self.start_local_machine();
            return Ok(());
        }

        let relay_fallback = parse_relay_fallback(relay_fallback_json.as_deref())?;
        let spec = RemoteConnectSpec {
            address: address.trim().to_owned(),
            pairing_code: pairing_code.trim().to_owned(),
            relay_fallback,
        };
        let label = if display_name.trim().is_empty() {
            id.clone()
        } else {
            display_name.trim().to_owned()
        };

        let gen_id = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let stop_flag = Arc::new(AtomicBool::new(false));
        {
            let mut map = self.machines.write().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get_mut(&id) {
                existing.stop_flag.store(true, Ordering::Release);
                if let Some(old_task) = existing.task.take() {
                    old_task.abort();
                }
                if let Some(old_client) = existing.client.take() {
                    old_client.close();
                }
            }
            map.insert(
                id.clone(),
                MachineEntry {
                    machine_id: id.clone(),
                    display_name: label,
                    is_local: false,
                    connection_state: "connecting".to_owned(),
                    hc_version: None,
                    error: None,
                    terminals: BTreeMap::new(),
                    templates: Vec::new(),
                    client: None,
                    generation: gen_id,
                    remote_spec: Some(spec),
                    stop_flag: Arc::clone(&stop_flag),
                    task: None,
                },
            );
        }

        let hub = Arc::clone(self);
        let id_task = id.clone();
        let task = self.runtime.spawn(async move {
            hub.run_machine_loop(id_task, gen_id, stop_flag).await;
        });

        if let Ok(mut map) = self.machines.write()
            && let Some(entry) = map.get_mut(&id)
            && entry.generation == gen_id
        {
            entry.task = Some(task);
        } else {
            task.abort();
        }
        self.emit_machines_snapshot();
        Ok(())
    }

    pub fn disconnect_machine(&self, machine_id: &str) -> Result<()> {
        let id = machine_id.trim();
        let mut removed_attaches = Vec::new();
        {
            let mut att = self.attachments.write().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<u64> = att
                .iter()
                .filter_map(|(&aid, entry)| (entry.machine_id == id).then_some(aid))
                .collect();
            for aid in ids {
                if let Some(entry) = att.remove(&aid) {
                    removed_attaches.push(entry);
                }
            }
        }
        for entry in removed_attaches {
            let _ = entry.client.close_channel(entry.channel);
        }

        let mut map = self.machines.write().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(id) else {
            return Ok(());
        };
        entry.stop_flag.store(true, Ordering::Release);
        if let Some(task) = entry.task.take() {
            task.abort();
        }
        if let Some(client) = entry.client.take() {
            client.close();
        }
        if entry.is_local {
            entry.connection_state = "disconnected".to_owned();
            entry.terminals.clear();
            entry.templates.clear();
            entry.error = None;
        } else {
            map.remove(id);
        }
        drop(map);
        self.emit_machines_snapshot();
        Ok(())
    }

    fn machine_client(&self, machine_id: &str) -> Result<Arc<HerdrFramedClient>> {
        let map = self.machines.read().unwrap_or_else(|e| e.into_inner());
        let entry = map
            .get(machine_id.trim())
            .with_context(|| format!("Unknown agent machine `{machine_id}`"))?;
        entry.client.clone().with_context(|| {
            entry
                .error
                .clone()
                .unwrap_or_else(|| format!("Machine `{machine_id}` is not connected to herdr-core"))
        })
    }

    pub fn run_terminal(&self, machine_id: &str, params_json: &str) -> Result<HerdrTerminal> {
        let client = self.machine_client(machine_id)?;
        let params: Value = if params_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(params_json).context("Invalid terminal.run JSON params")?
        };
        self.runtime.block_on(client.run_terminal(params))
    }

    pub fn attach_terminal(
        self: &Arc<Self>,
        machine_id: &str,
        terminal_address: &str,
        cols: u16,
        rows: u16,
    ) -> Result<u64> {
        let client = self.machine_client(machine_id)?;
        let machine_id_owned = machine_id.trim().to_owned();
        let term_owned = terminal_address.trim().to_owned();
        let attach_id = self.next_attach_id.fetch_add(1, Ordering::Relaxed);

        let hub_data = Arc::clone(self);
        let on_data: AttachDataCallback = Arc::new(move |bytes| {
            hub_data.emit_raw_output(attach_id, bytes);
        });

        let hub_close = Arc::clone(self);
        let close_machine = machine_id_owned.clone();
        let close_term = term_owned.clone();
        let on_close: AttachCloseCallback = Arc::new(move |reason| {
            hub_close
                .attachments
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&attach_id);
            hub_close.events.emit_json(
                EngineEventKind::AgentAttachState,
                attach_id,
                &AgentAttachStatePayload {
                    attach_id,
                    machine_id: close_machine.clone(),
                    terminal_address: close_term.clone(),
                    state: "closed".to_owned(),
                    cols: 0,
                    rows: 0,
                    error: reason,
                },
            );
        });

        let attached = self.runtime.block_on(client.attach_terminal(
            &term_owned,
            cols,
            rows,
            on_data,
            on_close,
        ))?;

        let actual_cols = if cols >= 2 {
            cols
        } else {
            attached.terminal.cols
        };
        let actual_rows = if rows >= 2 {
            rows
        } else {
            attached.terminal.rows
        };
        self.attachments
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                attach_id,
                AttachmentEntry {
                    machine_id: machine_id_owned.clone(),
                    terminal_address: term_owned.clone(),
                    channel: attached.channel,
                    automatic_input: attached.automatic_input,
                    client,
                },
            );

        self.events.emit_json(
            EngineEventKind::AgentAttachState,
            attach_id,
            &AgentAttachStatePayload {
                attach_id,
                machine_id: machine_id_owned,
                terminal_address: term_owned,
                state: "attached".to_owned(),
                cols: actual_cols,
                rows: actual_rows,
                error: None,
            },
        );
        Ok(attach_id)
    }

    pub fn detach_terminal(&self, attach_id: u64) -> Result<()> {
        let removed = self
            .attachments
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&attach_id);
        if let Some(entry) = removed {
            let _ = entry.client.close_channel(entry.channel);
            self.events.emit_json(
                EngineEventKind::AgentAttachState,
                attach_id,
                &AgentAttachStatePayload {
                    attach_id,
                    machine_id: entry.machine_id,
                    terminal_address: entry.terminal_address,
                    state: "closed".to_owned(),
                    cols: 0,
                    rows: 0,
                    error: None,
                },
            );
        }
        Ok(())
    }

    pub fn send_bytes(&self, attach_id: u64, bytes: &[u8], automatic_input: bool) -> Result<()> {
        let entry = {
            let guard = self.attachments.read().unwrap_or_else(|e| e.into_inner());
            let att = guard
                .get(&attach_id)
                .with_context(|| format!("Agent attach session {attach_id} is not active"))?;
            (
                Arc::clone(&att.client),
                att.channel,
                automatic_input && att.automatic_input,
            )
        };
        entry.0.send_channel_data(entry.1, bytes, entry.2)
    }

    pub fn resize_terminal(&self, attach_id: u64, cols: u16, rows: u16) -> Result<()> {
        let (client, channel) = {
            let guard = self.attachments.read().unwrap_or_else(|e| e.into_inner());
            let att = guard
                .get(&attach_id)
                .with_context(|| format!("Agent attach session {attach_id} is not active"))?;
            (Arc::clone(&att.client), att.channel)
        };
        client.resize_channel(channel, cols, rows)
    }

    pub fn set_focus(&self, attach_id: u64, focused: bool) -> Result<()> {
        let (client, channel) = {
            let guard = self.attachments.read().unwrap_or_else(|e| e.into_inner());
            let att = guard
                .get(&attach_id)
                .with_context(|| format!("Agent attach session {attach_id} is not active"))?;
            (Arc::clone(&att.client), att.channel)
        };
        client.focus_channel(channel, focused)
    }

    pub fn interrupt_terminal(&self, machine_id: &str, terminal_address: &str) -> Result<()> {
        let client = self.machine_client(machine_id)?;
        self.runtime
            .block_on(client.interrupt_terminal(terminal_address.trim()))
    }

    pub fn kill_terminal(&self, machine_id: &str, terminal_address: &str) -> Result<()> {
        let client = self.machine_client(machine_id)?;
        self.runtime
            .block_on(client.kill_terminal(terminal_address.trim()))
    }

    pub fn remove_terminal(&self, machine_id: &str, terminal_address: &str) -> Result<()> {
        let client = self.machine_client(machine_id)?;
        self.runtime
            .block_on(client.remove_terminal(terminal_address.trim()))
    }

    pub fn put_file(
        &self,
        machine_id: &str,
        terminal_address: &str,
        local_path: &str,
    ) -> Result<u64> {
        let client = self.machine_client(machine_id)?;
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let machine_owned = machine_id.trim().to_owned();
        let term_owned = terminal_address.trim().to_owned();
        let path_owned = PathBuf::from(local_path.trim());
        let events = Arc::clone(&self.events);

        self.runtime.spawn(async move {
            let payload = match client.put_file(&term_owned, &path_owned).await {
                Ok((landed_path, bytes)) => AgentFilePutResultPayload {
                    request_id,
                    machine_id: machine_owned,
                    terminal_address: term_owned,
                    path: Some(landed_path),
                    bytes: Some(bytes),
                    error: None,
                },
                Err(err) => AgentFilePutResultPayload {
                    request_id,
                    machine_id: machine_owned,
                    terminal_address: term_owned,
                    path: None,
                    bytes: None,
                    error: Some(format!("{err:#}")),
                },
            };
            events.emit_json(EngineEventKind::AgentFilePutResult, request_id, &payload);
        });
        Ok(request_id)
    }

    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut guard = self.output_slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.callback = None;
            guard.user_data = 0;
        }
        {
            let mut att = self.attachments.write().unwrap_or_else(|e| e.into_inner());
            for (_, entry) in att.drain() {
                let _ = entry.client.close_channel(entry.channel);
            }
        }
        let mut map = self.machines.write().unwrap_or_else(|e| e.into_inner());
        for (_, mut entry) in std::mem::take(&mut *map) {
            entry.stop_flag.store(true, Ordering::Release);
            if let Some(task) = entry.task.take() {
                task.abort();
            }
            if let Some(client) = entry.client.take() {
                client.close();
            }
        }
    }

    async fn run_machine_loop(
        self: Arc<Self>,
        machine_id: String,
        gen_id: u64,
        stop_flag: Arc<AtomicBool>,
    ) {
        let mut attempt = 0usize;
        while !stop_flag.load(Ordering::Acquire) && !self.shut_down.load(Ordering::Acquire) {
            if !self.is_current_generation(&machine_id, gen_id) {
                return;
            }
            self.set_machine_state(&machine_id, gen_id, "connecting", None, None);

            let res = self
                .run_single_connection(&machine_id, gen_id, &stop_flag)
                .await;

            if stop_flag.load(Ordering::Acquire)
                || self.shut_down.load(Ordering::Acquire)
                || !self.is_current_generation(&machine_id, gen_id)
            {
                return;
            }

            let err_msg = match res {
                Ok(()) => {
                    attempt = 0;
                    Some("Agent stream ended; reconnecting...".to_owned())
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    if msg.contains("was not found") {
                        self.set_machine_state(&machine_id, gen_id, "unavailable", None, Some(msg));
                        return;
                    }
                    Some(msg)
                }
            };

            self.set_machine_state(&machine_id, gen_id, "reconnecting", None, err_msg);
            let wait_s = CONNECT_BACKOFF_SECS[attempt.min(CONNECT_BACKOFF_SECS.len() - 1)];
            attempt = attempt.saturating_add(1);
            sleep(Duration::from_secs(wait_s)).await;
        }
    }

    async fn run_single_connection(
        self: &Arc<Self>,
        machine_id: &str,
        gen_id: u64,
        stop_flag: &Arc<AtomicBool>,
    ) -> Result<()> {
        let mut local_proc: Option<HcConnectProcess> = None;
        let mut remote_viewer: Option<ViewerSession> = None;
        let mut pump_tasks: Vec<JoinHandle<()>> = Vec::new();

        let (writer, reader): (Box<dyn AsyncWriteSend>, Box<dyn AsyncReadSend>) =
            if machine_id == LOCAL_MACHINE_ID {
                let mut proc_handle = spawn_hc_connect().await?;
                let (stdin, stdout) = proc_handle.split();
                let stdin = stdin.context("hc connect missing stdin")?;
                let stdout = stdout.context("hc connect missing stdout")?;
                local_proc = Some(proc_handle);
                (stdin, stdout)
            } else {
                let spec = {
                    let map = self.machines.read().unwrap_or_else(|e| e.into_inner());
                    map.get(machine_id)
                        .and_then(|e| e.remote_spec.clone())
                        .context("Missing remote connection spec")?
                };
                let viewer = connect_agent_quic_session(&spec).await?;
                let (mut quic_send, mut quic_recv) = viewer.open_agent_stream().await?;
                let (to_quic_w, mut to_quic_r) = tokio::io::duplex(STREAM_PUMP_BUFFER);
                let (mut from_quic_w, from_quic_r) = tokio::io::duplex(STREAM_PUMP_BUFFER);

                let t_up = tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut buf = vec![0u8; 32 * 1024];
                    while let Ok(n) = to_quic_r.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if quic_send.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = quic_send.finish();
                });

                let t_down = tokio::spawn(async move {
                    while let Ok(Some(chunk)) = quic_recv.read_chunk(32 * 1024).await {
                        if chunk.is_empty() {
                            continue;
                        }
                        if from_quic_w.write_all(&chunk).await.is_err() {
                            break;
                        }
                    }
                    let _ = from_quic_w.shutdown().await;
                });

                pump_tasks.push(t_up);
                pump_tasks.push(t_down);
                remote_viewer = Some(viewer);
                (Box::new(to_quic_w), Box::new(from_quic_r))
            };

        let client = Arc::new(HerdrFramedClient::connect(writer, reader).await?);
        let templates = client.list_templates().await.unwrap_or_default();
        let (initial_terminals, mut ev_rx) = client.subscribe_events().await?;

        self.install_connected_client(
            machine_id,
            gen_id,
            Arc::clone(&client),
            client.hc_version.clone(),
            initial_terminals,
            templates,
        );

        let loop_res = loop {
            if stop_flag.load(Ordering::Acquire)
                || self.shut_down.load(Ordering::Acquire)
                || client.is_closed()
                || !self.is_current_generation(machine_id, gen_id)
            {
                break Ok(());
            }
            match timeout(Duration::from_secs(20), ev_rx.recv()).await {
                Ok(Some(msg)) => {
                    self.apply_herdr_event(machine_id, gen_id, &msg);
                }
                Ok(None) => break Ok(()),
                Err(_) => {
                    if client.is_closed() {
                        break Ok(());
                    }
                }
            }
        };

        client.close();
        for task in pump_tasks {
            task.abort();
        }
        if let Some(mut proc_handle) = local_proc {
            proc_handle.terminate();
        }
        if let Some(viewer) = remote_viewer {
            viewer.disconnect().await;
        }
        loop_res
    }

    fn is_current_generation(&self, machine_id: &str, gen_id: u64) -> bool {
        self.machines
            .read()
            .ok()
            .and_then(|map| map.get(machine_id).map(|e| e.generation == gen_id))
            .unwrap_or(false)
    }

    fn set_machine_state(
        &self,
        machine_id: &str,
        gen_id: u64,
        state: &str,
        client: Option<Arc<HerdrFramedClient>>,
        error: Option<String>,
    ) {
        let mut changed = false;
        if let Ok(mut map) = self.machines.write()
            && let Some(entry) = map.get_mut(machine_id)
            && entry.generation == gen_id
        {
            entry.connection_state = state.to_owned();
            entry.client = client;
            entry.error = error;
            changed = true;
        }
        if changed {
            self.emit_machines_snapshot();
        }
    }

    fn install_connected_client(
        &self,
        machine_id: &str,
        gen_id: u64,
        client: Arc<HerdrFramedClient>,
        hc_version: Option<String>,
        initial_terminals: Vec<HerdrTerminal>,
        templates: Vec<HerdrTemplate>,
    ) {
        let mut notifications = Vec::new();
        let snapshot_opt = {
            let Ok(mut map) = self.machines.write() else {
                return;
            };
            let Some(entry) = map.get_mut(machine_id) else {
                return;
            };
            if entry.generation != gen_id {
                return;
            }
            let prev_terms = std::mem::take(&mut entry.terminals);
            for term in initial_terminals {
                if let Some((st, kind, msg)) =
                    detect_status_notification(prev_terms.get(&term.address), &term)
                {
                    notifications.push(AgentNotificationPayload {
                        machine_id: entry.machine_id.clone(),
                        display_name: entry.display_name.clone(),
                        terminal_address: term.address.clone(),
                        terminal_title: term_display_title(&term),
                        state: st.to_owned(),
                        kind: kind.map(ToOwned::to_owned),
                        msg: msg.map(ToOwned::to_owned),
                    });
                }
                entry.terminals.insert(term.address.clone(), term);
            }
            entry.templates = templates;
            entry.hc_version = hc_version;
            entry.connection_state = "connected".to_owned();
            entry.error = None;
            entry.client = Some(client);
            Some(build_machine_snapshot(entry))
        };

        if let Some(snap) = snapshot_opt {
            self.events
                .emit_json(EngineEventKind::AgentTerminalsUpdated, 0, &snap);
            self.emit_machines_snapshot();
        }
        for note in notifications {
            self.events
                .emit_json(EngineEventKind::AgentNotification, 0, &note);
        }
    }

    fn apply_herdr_event(&self, machine_id: &str, gen_id: u64, raw: &Value) {
        let method = raw.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "heartbeat" {
            return;
        }
        let Some(params) = raw.get("params") else {
            return;
        };

        let mut notification: Option<AgentNotificationPayload> = None;
        let snapshot_opt = {
            let Ok(mut map) = self.machines.write() else {
                return;
            };
            let Some(entry) = map.get_mut(machine_id) else {
                return;
            };
            if entry.generation != gen_id {
                return;
            }

            if method == "missed" {
                if let Some(terms_val) = params.get("terminals")
                    && let Ok(terms) =
                        serde_json::from_value::<Vec<HerdrTerminal>>(terms_val.clone())
                {
                    entry.terminals.clear();
                    for t in terms {
                        entry.terminals.insert(t.address.clone(), t);
                    }
                    Some(build_machine_snapshot(entry))
                } else {
                    None
                }
            } else if method == "event" {
                let ev_type = params.get("type").and_then(Value::as_str).unwrap_or("");
                let term_addr = params.get("terminal").and_then(Value::as_str).unwrap_or("");
                let data = params.get("data");

                let mut mutated = false;
                match ev_type {
                    "created" => {
                        if let Some(d) = data
                            && let Ok(term) = serde_json::from_value::<HerdrTerminal>(d.clone())
                        {
                            if let Some((st, kind, msg)) = detect_status_notification(None, &term) {
                                notification = Some(AgentNotificationPayload {
                                    machine_id: entry.machine_id.clone(),
                                    display_name: entry.display_name.clone(),
                                    terminal_address: term.address.clone(),
                                    terminal_title: term_display_title(&term),
                                    state: st.to_owned(),
                                    kind: kind.map(ToOwned::to_owned),
                                    msg: msg.map(ToOwned::to_owned),
                                });
                            }
                            entry.terminals.insert(term.address.clone(), term);
                            mutated = true;
                        }
                    }
                    "removed" => {
                        mutated = entry.terminals.remove(term_addr).is_some();
                    }
                    "finished" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr) {
                            term.state = "finished".to_owned();
                            term.status = None;
                            if let Some(d) = data {
                                term.exit_code =
                                    d.get("exit_code").and_then(Value::as_i64).map(|n| n as i32);
                                term.finished_ms = d.get("finished_ms").and_then(Value::as_u64);
                                term.reason = d
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned);
                            }
                            mutated = true;
                        }
                    }
                    "status" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(d) = data
                        {
                            let prev = term.clone();
                            let new_status: Option<HerdrStatus> = if d.is_null() {
                                None
                            } else if let Some(s) = d.get("status") {
                                serde_json::from_value(s.clone()).ok()
                            } else {
                                serde_json::from_value(d.clone()).ok()
                            };
                            term.status = new_status;
                            if let Some(ms) = d.get("status_ms").and_then(Value::as_u64) {
                                term.status_ms = Some(ms);
                            }
                            if let Some((st, kind, msg)) =
                                detect_status_notification(Some(&prev), term)
                            {
                                notification = Some(AgentNotificationPayload {
                                    machine_id: entry.machine_id.clone(),
                                    display_name: entry.display_name.clone(),
                                    terminal_address: term.address.clone(),
                                    terminal_title: term_display_title(term),
                                    state: st.to_owned(),
                                    kind: kind.map(ToOwned::to_owned),
                                    msg: msg.map(ToOwned::to_owned),
                                });
                            }
                            mutated = true;
                        }
                    }
                    "title" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(title) = data
                                .and_then(|d| d.get("title").or(Some(d)))
                                .and_then(Value::as_str)
                        {
                            term.title = title.to_owned();
                            mutated = true;
                        }
                    }
                    "size" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(d) = data
                        {
                            if let Some(c) = d.get("cols").and_then(Value::as_u64) {
                                term.cols = c as u16;
                            }
                            if let Some(r) = d.get("rows").and_then(Value::as_u64) {
                                term.rows = r as u16;
                            }
                            mutated = true;
                        }
                    }
                    "keep" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(k) = data
                                .and_then(|d| d.get("keep").or(Some(d)))
                                .and_then(Value::as_bool)
                        {
                            term.keep = k;
                            mutated = true;
                        }
                    }
                    "turn" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(turn) = data
                                .and_then(|d| d.get("turn").or(Some(d)))
                                .and_then(Value::as_u64)
                        {
                            term.turn = turn;
                            mutated = true;
                        }
                    }
                    "labels" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr)
                            && let Some(d) = data
                            && let Ok(labels) =
                                serde_json::from_value::<BTreeMap<String, String>>(d.clone())
                        {
                            term.labels = labels;
                            mutated = true;
                        }
                    }
                    "restarted" | "lost" => {
                        if let Some(term) = entry.terminals.get_mut(term_addr) {
                            term.state = "live".to_owned();
                            mutated = true;
                        }
                    }
                    _ => {}
                }
                mutated.then(|| build_machine_snapshot(entry))
            } else {
                None
            }
        };

        if let Some(snap) = snapshot_opt {
            self.events
                .emit_json(EngineEventKind::AgentTerminalsUpdated, 0, &snap);
            self.emit_machines_snapshot();
        }
        if let Some(note) = notification {
            self.events
                .emit_json(EngineEventKind::AgentNotification, 0, &note);
        }
    }

    fn emit_machines_snapshot(&self) {
        let snapshots = self.list_machines_snapshot();
        self.events
            .emit_json(EngineEventKind::AgentMachinesUpdated, 0, &snapshots);
    }
}

impl Drop for AgentHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn build_machine_snapshot(entry: &MachineEntry) -> AgentMachineSnapshot {
    let mut terminals: Vec<HerdrTerminal> = entry.terminals.values().cloned().collect();
    terminals.sort_by(|a, b| {
        let live_cmp = (a.state != "live").cmp(&(b.state != "live"));
        live_cmp.then_with(|| b.created_ms.cmp(&a.created_ms))
    });
    AgentMachineSnapshot {
        machine_id: entry.machine_id.clone(),
        display_name: entry.display_name.clone(),
        is_local: entry.is_local,
        connection_state: entry.connection_state.clone(),
        hc_version: entry.hc_version.clone(),
        error: entry.error.clone(),
        terminals,
        templates: entry.templates.clone(),
    }
}

fn term_display_title(term: &HerdrTerminal) -> String {
    if !term.title.trim().is_empty() {
        term.title.clone()
    } else if let Some(name) = term.name.as_deref().filter(|s| !s.trim().is_empty()) {
        name.to_owned()
    } else {
        term.address.clone()
    }
}

fn hostname_label() -> String {
    #[cfg(unix)]
    {
        if let Ok(name) = std::env::var("HOSTNAME")
            && !name.trim().is_empty()
        {
            return name;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(name) = std::env::var("COMPUTERNAME")
            && !name.trim().is_empty()
        {
            return name;
        }
    }
    "This Device".to_owned()
}

fn parse_relay_fallback(raw: Option<&str>) -> Result<Option<RelayFallbackContext>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed: RelayFallbackParams =
        serde_json::from_str(trimmed).context("Invalid relay_fallback JSON")?;
    Ok(Some(RelayFallbackContext {
        server_url: parsed.server_url,
        token: parsed.token,
        device_id: parsed.device_id,
        iroh_endpoint_id: parsed.iroh_endpoint_id,
        iroh_relay_url: parsed.iroh_relay_url,
        iroh_direct_addrs: parsed.iroh_direct_addrs,
    }))
}

async fn connect_agent_quic_session(spec: &RemoteConnectSpec) -> Result<ViewerSession> {
    let pairing =
        Pairing::parse(&spec.pairing_code).context("Invalid pairing code for agent connection")?;
    let addr: SocketAddrV4 = if spec.address.is_empty() {
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
    } else {
        spec.address
            .parse()
            .with_context(|| format!("Invalid remote host address `{}`", spec.address))?
    };

    if let Some(relay_ctx) = spec.relay_fallback.clone() {
        connect_viewer_with_optional_relay(
            addr,
            pairing,
            StreamPreference::input_only(),
            Some(relay_ctx),
        )
        .await
    } else {
        ViewerSession::connect_with_options(
            addr,
            pairing,
            StreamPreference::input_only(),
            ViewerConnectOptions { input_only: true },
        )
        .await
    }
}
