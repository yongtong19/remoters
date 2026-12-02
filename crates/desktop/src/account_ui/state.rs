use std::{
    net::SocketAddrV4,
    sync::{Arc, mpsc},
};

use gpui::{Context, Entity, Window, prelude::*};
use gpui_component::input::InputState;
use remoters_core::{
    account::{AccountClient, AccountUser, DeviceRecord, WolRequest, WolResponse},
    network::Pairing,
};

use crate::{
    Desktop,
    account::{AccountEvent, AccountRuntime, LocalSharingSnapshot},
};

use super::helpers::{
    TotpLoginState, next_selection_after_removal, reconcile_selection_with_devices,
    resolve_selected_device,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AuthMode {
    #[default]
    SignIn,
    Register,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum AccountSelection {
    #[default]
    None,
    Auth,
    Device(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceStatusKind {
    Sharing,
    Online,
    Offline,
}

pub struct AccountConnectTarget {
    pub address: SocketAddrV4,
    pub pairing: Pairing,
}

pub struct AccountState {
    pub runtime: AccountRuntime,
    pub user: Option<AccountUser>,
    pub devices: Vec<DeviceRecord>,
    pub devices_loaded: bool,
    pub devices_error: Option<String>,
    pub pending_remove_device_id: Option<String>,
    pub wol_busy_device_id: Option<String>,
    pub wol_feedback: Option<(String, String, bool)>,
    pub wol_rx: Option<mpsc::Receiver<(String, Result<WolResponse, String>)>>,
    pub selection: AccountSelection,
    pub auth_mode: AuthMode,
    pub auth_busy: bool,
    pub auth_error: Option<String>,
    pub show_password: bool,
    pub totp_state: TotpLoginState,
    pub server_url: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub totp_code: Entity<InputState>,
    pub display_name: Entity<InputState>,
    pub invite_code: Entity<InputState>,
}

impl AccountState {
    pub fn new(
        window: &mut Window,
        cli_server_override: Option<String>,
        suppress_idle_heartbeat: bool,
        wake: std::sync::Arc<tokio::sync::Notify>,
        control_handler: Option<std::sync::Arc<dyn crate::account::HostControlHandler>>,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let runtime = AccountRuntime::start_with_control(
            cli_server_override,
            LocalSharingSnapshot {
                suppress_heartbeat: suppress_idle_heartbeat,
                service_mode: Some("desktop".to_owned()),
                ..Default::default()
            },
            wake,
            control_handler,
        );
        let initial_server = runtime.initial_server_url().to_owned();
        let initial_user = runtime.initial_user().cloned();

        let s = crate::i18n::tr();
        let server_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("http://127.0.0.1:8787")
                .default_value(initial_server)
        });
        let username = cx.new(|cx| InputState::new(window, cx).placeholder(s.username_placeholder));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(s.password)
                .masked(true)
        });
        let totp_code =
            cx.new(|cx| InputState::new(window, cx).placeholder(s.totp_code_placeholder));
        let display_name =
            cx.new(|cx| InputState::new(window, cx).placeholder(s.display_name_placeholder));
        let invite_code =
            cx.new(|cx| InputState::new(window, cx).placeholder(s.invite_code_placeholder));

        Self {
            runtime,
            user: initial_user,
            devices: Vec::new(),
            devices_loaded: false,
            devices_error: None,
            pending_remove_device_id: None,
            wol_busy_device_id: None,
            wol_feedback: None,
            wol_rx: None,
            selection: AccountSelection::None,
            auth_mode: AuthMode::SignIn,
            auth_busy: false,
            auth_error: None,
            show_password: false,
            totp_state: TotpLoginState::default(),
            server_url,
            username,
            password,
            totp_code,
            display_name,
            invite_code,
        }
    }

    pub fn is_active_workspace(&self) -> bool {
        !matches!(self.selection, AccountSelection::None)
    }

    pub fn selected_device(&self) -> Option<&DeviceRecord> {
        resolve_selected_device(&self.devices, &self.selection)
    }

    pub fn local_device_id(&self) -> &str {
        self.runtime.device_id()
    }

    pub fn sync_sharing(&self, snapshot: LocalSharingSnapshot) {
        self.runtime.update_sharing(snapshot);
    }

    pub fn reset_totp(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.totp_state.reset();
        self.totp_code
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn open_auth(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.selection = AccountSelection::Auth;
        self.auth_error = None;
        self.reset_totp(window, cx);
        self.username
            .update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn poll(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> (bool, Option<(String, bool)>) {
        let mut changed = false;
        let mut status_notice = None;
        if let Some(rx) = self.wol_rx.as_ref()
            && let Ok((device_id, result)) = rx.try_recv()
        {
            changed = true;
            if self.wol_busy_device_id.as_deref() == Some(device_id.as_str()) {
                self.wol_busy_device_id = None;
            }
            self.wol_rx = None;
            match result {
                Ok(resp) => {
                    self.wol_feedback = Some((
                        device_id,
                        crate::i18n::fmt_wol_sent(&resp.mac_address),
                        false,
                    ));
                }
                Err(err) => {
                    self.wol_feedback = Some((device_id, crate::i18n::fmt_wol_failed(&err), true));
                }
            }
        }
        for event in self.runtime.events.try_iter() {
            changed = true;
            match event {
                AccountEvent::AuthBusy(busy) => {
                    self.auth_busy = busy;
                }
                AccountEvent::SignedIn { server_url, user } => {
                    self.user = Some(user);
                    self.auth_busy = false;
                    self.auth_error = None;
                    self.totp_state.on_signed_in();
                    self.password
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.totp_code
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.invite_code
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.server_url
                        .update(cx, |input, cx| input.set_value(server_url, window, cx));
                    if matches!(self.selection, AccountSelection::Auth) {
                        self.selection = AccountSelection::None;
                    }
                }
                AccountEvent::SignedOut { message, is_error } => {
                    self.user = None;
                    self.devices.clear();
                    self.devices_loaded = false;
                    self.devices_error = None;
                    self.pending_remove_device_id = None;
                    self.auth_busy = false;
                    self.auth_error = None;
                    self.totp_state.reset();
                    self.totp_code
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.invite_code
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    if matches!(self.selection, AccountSelection::Device(_)) {
                        self.selection = AccountSelection::None;
                    }
                    if let Some(message) = message {
                        status_notice = Some((message, is_error));
                    }
                }
                AccountEvent::TotpRequired(prompt) => {
                    self.auth_busy = false;
                    self.auth_error = None;
                    self.totp_state.on_totp_required(prompt);
                    self.totp_code
                        .update(cx, |input, cx| input.focus(window, cx));
                }
                AccountEvent::AuthError(error) => {
                    self.auth_busy = false;
                    self.auth_error = Some(error);
                }
                AccountEvent::DevicesUpdated(devices) => {
                    self.devices_loaded = true;
                    self.devices_error = None;
                    if let Some((dev_id, _, _)) = &self.wol_feedback
                        && devices.iter().any(|d| &d.device_id == dev_id && d.online)
                    {
                        self.wol_feedback = None;
                    }
                    self.selection = reconcile_selection_with_devices(&self.selection, &devices);
                    self.devices = devices;
                }
                AccountEvent::DevicesSyncFailed(error) => {
                    self.devices_error = Some(error);
                }
                AccountEvent::DeviceRemoved(device_id) => {
                    self.devices.retain(|device| device.device_id != device_id);
                    self.selection = next_selection_after_removal(&self.selection, &device_id);
                    if self.pending_remove_device_id.as_deref() == Some(device_id.as_str()) {
                        self.pending_remove_device_id = None;
                    }
                    status_notice = Some((crate::i18n::tr().device_removed.to_owned(), false));
                }
                AccountEvent::RelayInfoUpdated(_) => {}
                AccountEvent::ActionError(error) => {
                    status_notice = Some((error, true));
                }
            }
        }
        (changed, status_notice)
    }

    pub fn wake_device(
        &mut self,
        device_id: String,
        mac_address: String,
        wake: Arc<tokio::sync::Notify>,
    ) {
        if self.wol_busy_device_id.is_some() {
            return;
        }
        let Some((server_url, token)) = self.runtime.auth_credentials() else {
            self.wol_feedback = Some((
                device_id,
                crate::i18n::fmt_wol_failed("Not signed in"),
                true,
            ));
            return;
        };
        self.wol_busy_device_id = Some(device_id.clone());
        if self
            .wol_feedback
            .as_ref()
            .is_some_and(|(id, _, _)| id == &device_id)
        {
            self.wol_feedback = None;
        }
        let (tx, rx) = mpsc::channel();
        self.wol_rx = Some(rx);
        let req_device_id = device_id.clone();
        let _ = std::thread::Builder::new()
            .name("account-wol".into())
            .spawn(move || {
                let result = (|| -> anyhow::Result<WolResponse> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    rt.block_on(async move {
                        let client = AccountClient::new(&server_url)?;
                        client
                            .send_wol(
                                &token,
                                &req_device_id,
                                &WolRequest {
                                    mac_address: Some(mac_address),
                                    ..Default::default()
                                },
                            )
                            .await
                    })
                })()
                .map_err(|err| format!("{err:#}"));
                let _ = tx.send((device_id, result));
                wake.notify_one();
            });
    }

    pub(crate) fn submit_auth(&mut self, cx: &mut Context<Desktop>) {
        if self.auth_busy {
            return;
        }
        let s = crate::i18n::tr();
        let server_url = self.server_url.read(cx).value().trim().to_owned();
        let username = self.username.read(cx).value().trim().to_owned();
        let password = self.password.read(cx).value().to_string();
        if server_url.is_empty() {
            self.auth_error = Some(s.err_enter_server_url.to_owned());
            cx.notify();
            return;
        }
        if username.is_empty() {
            self.auth_error = Some(s.err_enter_username.to_owned());
            cx.notify();
            return;
        }
        if password.is_empty() {
            self.auth_error = Some(s.err_enter_password.to_owned());
            cx.notify();
            return;
        }
        match self.auth_mode {
            AuthMode::SignIn => {
                let raw_totp = self.totp_code.read(cx).value().to_string();
                let totp_code = match self.totp_state.validate_submission(&raw_totp) {
                    Ok(code) => code,
                    Err(err_msg) => {
                        self.auth_error = Some(err_msg.to_owned());
                        cx.notify();
                        return;
                    }
                };
                self.auth_error = None;
                self.auth_busy = true;
                self.runtime
                    .sign_in_with_totp(server_url, username, password, totp_code);
            }
            AuthMode::Register => {
                self.auth_error = None;
                self.auth_busy = true;
                let raw_display = self.display_name.read(cx).value().trim().to_owned();
                let display_name = (!raw_display.is_empty()).then_some(raw_display);
                let raw_invite = self.invite_code.read(cx).value().trim().to_owned();
                let invite_code = (!raw_invite.is_empty()).then_some(raw_invite);
                self.runtime
                    .register(server_url, username, password, display_name, invite_code);
            }
        }
        cx.notify();
    }
}
