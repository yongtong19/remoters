use std::{net::Ipv4Addr, sync::OnceLock, thread, time::Duration};

use anyhow::{Context, Result, anyhow};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::{jboolean, jint, jlong, jstring},
};
use remoters_core::{
    account::{
        AccountClient, CreateDeviceShareRequest, CreateGuestInviteRequest,
        CreateRegistrationInviteRequest, LoginRequest, RegisterRequest, UpdateDeviceRequest,
        WolRequest,
    },
    network::{
        self,
        discovery::{DiscoveryScanner, InterfaceAddress},
    },
};

use crate::{
    jni_bridge::{
        make_jstring, read_jstring, read_nullable_jstring, read_optional_trimmed_jstring,
    },
    types::{
        DiscoveredHostDto, account_error_json, audit_logs_success_json, auth_success_json,
        device_command_success_json, device_share_success_json, device_shares_success_json,
        device_success_json, devices_success_json_with_relay, discovery_success_json, error_json,
        guest_invite_success_json, guest_invites_success_json, ok_json, parse_device_command,
        registration_invite_success_json, registration_invites_success_json, sessions_success_json,
        totp_setup_success_json, user_success_json, wol_success_json,
    },
};

const DEFAULT_DISCOVERY_TIMEOUT_MS: i32 = 1200;
const MIN_DISCOVERY_TIMEOUT_MS: i32 = 100;
const MAX_DISCOVERY_TIMEOUT_MS: i32 = 10_000;
const ANDROID_DEVICE_LABEL: &str = "Android";

static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();

fn runtime() -> Result<&'static tokio::runtime::Runtime> {
    let res = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| format!("Failed to initialize async runtime: {error}"))
    });
    match res {
        Ok(rt) => Ok(rt),
        Err(message) => Err(anyhow!("{message}")),
    }
}

fn finish_account_json(env: &mut JNIEnv<'_>, result: Result<String>) -> jstring {
    let json = match result {
        Ok(json) => json,
        Err(error) => account_error_json(&error),
    };
    make_jstring(env, &json)
}

fn local_interface_addresses() -> Vec<InterfaceAddress> {
    let mut interfaces: Vec<InterfaceAddress> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) if network::is_allowed_ip(v4.ip) && !v4.ip.is_loopback() => {
                let broadcast = v4.broadcast.or_else(|| subnet_broadcast(v4.ip, v4.netmask));
                Some(InterfaceAddress {
                    ip: v4.ip,
                    broadcast,
                })
            }
            _ => None,
        })
        .collect();
    interfaces.sort_by_key(|iface| (iface.ip, iface.broadcast.is_none()));
    interfaces.dedup_by_key(|iface| iface.ip);
    interfaces.push(InterfaceAddress {
        ip: Ipv4Addr::LOCALHOST,
        broadcast: None,
    });
    interfaces
}

fn subnet_broadcast(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Ipv4Addr> {
    let mask = u32::from(netmask);
    if mask == u32::MAX {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(ip) | !mask))
}

fn login_blocking(
    server_url: &str,
    username: &str,
    password: &str,
    totp_code: Option<String>,
) -> Result<String> {
    let client = AccountClient::new(server_url)?;
    let req = LoginRequest {
        username: username.to_owned(),
        password: password.to_owned(),
        totp_code,
        device_label: Some(ANDROID_DEVICE_LABEL.to_owned()),
    };
    let session = runtime()?.block_on(client.login_with_options(&req))?;
    Ok(auth_success_json(session))
}

fn register_blocking(
    server_url: &str,
    username: &str,
    display_name: Option<String>,
    password: &str,
    invite_code: Option<String>,
) -> Result<String> {
    let client = AccountClient::new(server_url)?;
    let req = RegisterRequest {
        username: username.to_owned(),
        password: password.to_owned(),
        display_name,
        invite_code,
        device_label: Some(ANDROID_DEVICE_LABEL.to_owned()),
    };
    let session = runtime()?.block_on(client.register_with_options(&req))?;
    Ok(auth_success_json(session))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountLogin<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    username: JString<'local>,
    password: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let username = read_jstring(&mut env, &username)?;
        let password = read_jstring(&mut env, &password)?;
        login_blocking(&server_url, &username, &password, None)
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountLoginWithTotp<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    username: JString<'local>,
    password: JString<'local>,
    totp_code: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let username = read_jstring(&mut env, &username)?;
        let password = read_jstring(&mut env, &password)?;
        let totp_code = read_optional_trimmed_jstring(&mut env, &totp_code)?;
        login_blocking(&server_url, &username, &password, totp_code)
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRegister<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    username: JString<'local>,
    display_name: JString<'local>,
    password: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let username = read_jstring(&mut env, &username)?;
        let display_name = read_optional_trimmed_jstring(&mut env, &display_name)?;
        let password = read_jstring(&mut env, &password)?;
        register_blocking(&server_url, &username, display_name, &password, None)
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRegisterWithInvite<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    username: JString<'local>,
    display_name: JString<'local>,
    password: JString<'local>,
    invite_code: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let username = read_jstring(&mut env, &username)?;
        let display_name = read_optional_trimmed_jstring(&mut env, &display_name)?;
        let password = read_jstring(&mut env, &password)?;
        let invite_code = read_optional_trimmed_jstring(&mut env, &invite_code)?;
        register_blocking(&server_url, &username, display_name, &password, invite_code)
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountMe<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let user = runtime()?.block_on(client.me(&token))?;
        Ok(user_success_json(user))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountLogout<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.logout(&token))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountChangePassword<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    current_password: JString<'local>,
    new_password: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let current_password = read_jstring(&mut env, &current_password)?;
        let new_password = read_jstring(&mut env, &new_password)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.change_password(&token, &current_password, &new_password))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListSessions<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let sessions = runtime()?.block_on(client.list_sessions(&token))?;
        Ok(sessions_success_json(sessions))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeSession<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    session_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let session_id = read_jstring(&mut env, &session_id)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.revoke_session(&token, &session_id))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountSetupTotp<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let setup = runtime()?.block_on(client.setup_totp(&token))?;
        Ok(totp_setup_success_json(setup))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountEnableTotp<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    code: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let code = read_jstring(&mut env, &code)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.enable_totp(&token, code.trim()))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountDisableTotp<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    password: JString<'local>,
    code: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let password = read_nullable_jstring(&mut env, &password)?.filter(|s| !s.is_empty());
        let code = read_optional_trimmed_jstring(&mut env, &code)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.disable_totp(
            &token,
            password.as_deref(),
            code.as_deref(),
        ))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListRegistrationInvites<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let invites = runtime()?.block_on(client.list_registration_invites(&token))?;
        Ok(registration_invites_success_json(invites))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountCreateRegistrationInvite<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    max_uses: jint,
    expires_in_secs: jlong,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let req = CreateRegistrationInviteRequest {
            max_uses: (max_uses > 0).then_some(max_uses as u32),
            expires_in_secs: (expires_in_secs > 0).then_some(expires_in_secs as u64),
        };
        let invite = runtime()?.block_on(client.create_registration_invite(&token, &req))?;
        Ok(registration_invite_success_json(invite))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeRegistrationInvite<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    invite_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let invite_id = read_jstring(&mut env, &invite_id)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.revoke_registration_invite(&token, &invite_id))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListDevices<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let client = AccountClient::new(&server_url)?;
        let (devices_res, relay_res) = runtime()?.block_on(async {
            tokio::join!(client.list_devices(&token), client.relay_info())
        });
        let devices = devices_res?;
        let relay_enabled = relay_res.ok().is_some_and(|info| info.enabled);
        Ok(devices_success_json_with_relay(devices, relay_enabled))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountUpdateDevice<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    payload_json: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let payload_json = read_jstring(&mut env, &payload_json)?;
        let req: UpdateDeviceRequest =
            serde_json::from_str(&payload_json).context("Invalid device update JSON.")?;
        let client = AccountClient::new(&server_url)?;
        let (device_res, relay_res) = runtime()?.block_on(async {
            tokio::join!(
                client.update_device(&token, &device_id, &req),
                client.relay_info()
            )
        });
        let device = device_res?;
        let relay_enabled = relay_res.ok().is_some_and(|info| info.enabled);
        Ok(device_success_json(device, relay_enabled))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountDeleteDevice<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.delete_device(&token, &device_id))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountSendDeviceCommand<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    command_type: JString<'local>,
    payload_json: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let command_type = read_jstring(&mut env, &command_type)?;
        let payload_json = read_optional_trimmed_jstring(&mut env, &payload_json)?;
        let command = parse_device_command(&command_type, payload_json.as_deref())?;
        let client = AccountClient::new(&server_url)?;
        let response =
            runtime()?.block_on(client.send_device_command(&token, &device_id, &command))?;
        Ok(device_command_success_json(response))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountSendDeviceWol<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    mac_address: JString<'local>,
    broadcast_addr: JString<'local>,
    relay_via_device_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let req = WolRequest {
            mac_address: read_optional_trimmed_jstring(&mut env, &mac_address)?,
            broadcast_addr: read_optional_trimmed_jstring(&mut env, &broadcast_addr)?,
            relay_via_device_id: read_optional_trimmed_jstring(&mut env, &relay_via_device_id)?,
        };
        let client = AccountClient::new(&server_url)?;
        let response = runtime()?.block_on(client.send_wol(&token, &device_id, &req))?;
        Ok(wol_success_json(response))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListDeviceShares<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let client = AccountClient::new(&server_url)?;
        let shares = runtime()?.block_on(client.list_device_shares(&token, &device_id))?;
        Ok(device_shares_success_json(shares))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountCreateDeviceShare<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    username: JString<'local>,
    permission: JString<'local>,
    allow_file_transfer: jboolean,
    require_approval: jboolean,
    expires_in_secs: jlong,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let username = read_jstring(&mut env, &username)?;
        let permission = read_jstring(&mut env, &permission)?;
        let req = CreateDeviceShareRequest {
            username: username.trim().to_owned(),
            permission: permission.trim().to_owned(),
            allow_file_transfer: allow_file_transfer != 0,
            require_approval: require_approval != 0,
            expires_in_secs: (expires_in_secs > 0).then_some(expires_in_secs as u64),
        };
        let client = AccountClient::new(&server_url)?;
        let share = runtime()?.block_on(client.create_device_share(&token, &device_id, &req))?;
        Ok(device_share_success_json(share))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeDeviceShare<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    grantee_user_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let grantee_user_id = read_jstring(&mut env, &grantee_user_id)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.revoke_device_share(&token, &device_id, &grantee_user_id))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListGuestInvites<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let client = AccountClient::new(&server_url)?;
        let invites = runtime()?.block_on(client.list_guest_invites(&token, &device_id))?;
        Ok(guest_invites_success_json(invites))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountCreateGuestInvite<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    label: JString<'local>,
    permission: JString<'local>,
    max_uses: jint,
    expires_in_secs: jlong,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let label = read_optional_trimmed_jstring(&mut env, &label)?;
        let permission = read_jstring(&mut env, &permission)?;
        let req = CreateGuestInviteRequest {
            label,
            permission: permission.trim().to_owned(),
            max_uses: max_uses.max(0) as u32,
            expires_in_secs: if expires_in_secs > 0 {
                expires_in_secs as u64
            } else {
                3600
            },
        };
        let client = AccountClient::new(&server_url)?;
        let invite = runtime()?.block_on(client.create_guest_invite(&token, &device_id, &req))?;
        Ok(guest_invite_success_json(invite))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeGuestInvite<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    invite_id: JString<'local>,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_jstring(&mut env, &device_id)?;
        let invite_id = read_jstring(&mut env, &invite_id)?;
        let client = AccountClient::new(&server_url)?;
        runtime()?.block_on(client.revoke_guest_invite(&token, &device_id, &invite_id))?;
        Ok(ok_json())
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_accountListAuditLogs<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    server_url: JString<'local>,
    token: JString<'local>,
    device_id: JString<'local>,
    limit: jint,
) -> jstring {
    let result = (|| -> Result<String> {
        let server_url = read_jstring(&mut env, &server_url)?;
        let token = read_jstring(&mut env, &token)?;
        let device_id = read_optional_trimmed_jstring(&mut env, &device_id)?;
        let limit_opt = (limit > 0).then_some(limit as u32);
        let client = AccountClient::new(&server_url)?;
        let logs =
            runtime()?.block_on(client.list_audit_logs(&token, device_id.as_deref(), limit_opt))?;
        Ok(audit_logs_success_json(logs))
    })();
    finish_account_json(&mut env, result)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_discoverNearby<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    timeout_ms: jint,
) -> jstring {
    let result = (|| -> Result<String> {
        let clamped_ms = if timeout_ms <= 0 {
            DEFAULT_DISCOVERY_TIMEOUT_MS
        } else {
            timeout_ms.clamp(MIN_DISCOVERY_TIMEOUT_MS, MAX_DISCOVERY_TIMEOUT_MS)
        } as u64;
        let scanner = DiscoveryScanner::start(local_interface_addresses())?;
        let wait = Duration::from_millis(clamped_ms);
        if clamped_ms >= 500 {
            let half = wait / 2;
            thread::sleep(half);
            scanner.probe();
            thread::sleep(wait.saturating_sub(half));
        } else {
            thread::sleep(wait);
        }
        let hosts = scanner
            .hosts()
            .into_iter()
            .map(|host| DiscoveredHostDto {
                instance_id: host.instance_id,
                address: host.address.to_string(),
                host_name: host.host_name,
                platform: host.platform,
                display_label: host.display_label,
                view_only: host.view_only,
            })
            .collect();
        Ok(discovery_success_json(hosts))
    })();
    let json = match result {
        Ok(json) => json,
        Err(error) => error_json(error),
    };
    make_jstring(&mut env, &json)
}
