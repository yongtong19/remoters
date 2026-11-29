use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1,
    header::{
        ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
        AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_TYPE, HOST, HeaderValue,
        SEC_WEBSOCKET_ACCEPT, UPGRADE,
    },
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use remoters_core::{
    DEFAULT_PORT,
    account::{
        ACCESS_ROLE_OWNER, ApiErrorResponse, AuditLogsResponse, ChangePasswordRequest,
        CreateDeviceShareRequest, CreateGuestInviteRequest, CreateRegistrationInviteRequest,
        DeviceHeartbeat, DeviceRecord, DeviceResponse, DeviceShareResponse, DeviceSharesResponse,
        DevicesResponse, GuestInviteResponse, GuestInvitesResponse, HealthResponse,
        HostApprovalRequest, HostApprovalResponse, LoginRequest, MeResponse, PERM_CONTROL,
        PERM_VIEW_ONLY, RecordAuditEventRequest, RegisterRequest, RegistrationInviteResponse,
        RegistrationInvitesResponse, RelayInfoResponse, RelayTicketRequest, RelayTicketResponse,
        ServerToHostCommand, SessionsResponse, TotpCodeRequest, TotpDisableRequest,
        UpdateDeviceRequest, WebRtcIceServersResponse, WolRequest, WolResponse,
        decode_path_segment,
    },
    network::is_allowed_ip,
    session::webrtc::{WebRtcOfferFormat, WebRtcOfferResponse},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
    time::timeout,
};

use crate::{
    config::ServerConfig,
    control_hub::{
        ControlHub, ControlHubError, DEFAULT_APPROVAL_TIMEOUT, DEFAULT_COMMAND_TIMEOUT,
        format_mac_address, parse_mac_address, resolve_wol_broadcast_addr, run_host_ws_connection,
        send_wol_udp_packet, validate_websocket_upgrade_headers,
    },
    relay::RelayServer,
    store::{AccountStore, DeviceAccessGrant, NewAuditLog, StoreError, unix_now_ms},
    turn::TurnManager,
};

const MAX_BODY_BYTES: usize = 128 * 1024;
const MAX_PROXY_RESPONSE_BYTES: usize = 512 * 1024;
const PROXY_TIMEOUT: Duration = Duration::from_secs(10);
const WEBRTC_WS_OFFER_TIMEOUT: Duration = Duration::from_secs(15);
const APPROVAL_GRANT_TTL: Duration = Duration::from_secs(120);
const RELAY_TICKET_TTL_MS: u64 = 300_000;
const DEFAULT_AUDIT_LIMIT: u32 = 100;
const JSON_CONTENT_TYPE: &str = "application/json";

const WEB_INDEX_HTML: &str = include_str!("../../../web/dist/index.html");
const WEB_APP_CSS: &str = include_str!("../../../web/dist/app.css");
const WEB_APP_JS: &str = include_str!("../../../web/dist/app.js");
const WEB_MANIFEST: &str = include_str!("../../../web/dist/manifest.webmanifest");
const WEB_ICON_SVG: &str = include_str!("../../../web/dist/icon.svg");

#[derive(Deserialize)]
struct WebRtcProxyOfferRequest {
    #[serde(default)]
    address: String,
    #[serde(default)]
    signaling_port: Option<u16>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    guest_token: Option<String>,
    #[serde(default)]
    code: String,
    sdp: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    max_fps: Option<u16>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    bitrate_mbps: Option<u16>,
}

#[derive(Serialize)]
struct HostWebRtcOfferRequest {
    code: String,
    sdp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_fps: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bitrate_mbps: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    view_only: Option<bool>,
}

struct ServerState {
    config: ServerConfig,
    store: Arc<AccountStore>,
    control_hub: Arc<ControlHub>,
    turn: Arc<TurnManager>,
    relay: Option<RelayServer>,
    shutdown_tx: watch::Sender<bool>,
}

/// Running HTTP/1.1 account, device directory, host control WS hub, Web/PWA,
/// hardened WebRTC signaling proxy, and optional embedded `iroh-relay` server.
pub struct AccountServer {
    local_addr: SocketAddr,
    state: Arc<ServerState>,
    task: JoinHandle<()>,
}

impl AccountServer {
    pub async fn bind(config: ServerConfig) -> Result<Self> {
        let store = Arc::new(AccountStore::open(&config.database).await?);
        let relay = match config.relay_bind {
            Some(relay_bind) => Some(
                RelayServer::bind(relay_bind, config.public_host.clone())
                    .await
                    .with_context(|| {
                        format!("Could not bind embedded iroh-relay on {relay_bind}.")
                    })?,
            ),
            None => None,
        };
        let control_hub = Arc::new(ControlHub::new());
        let turn = Arc::new(TurnManager::from_config(&config));
        let listener = TcpListener::bind(config.bind)
            .await
            .with_context(|| format!("Could not bind account server on {}.", config.bind))?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let state = Arc::new(ServerState {
            config,
            store,
            control_hub,
            turn,
            relay,
            shutdown_tx,
        });

        let task_state = state.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, peer)) = accepted else {
                            break;
                        };
                        let conn_state = task_state.clone();
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let service = service_fn(move |req| {
                                let state = conn_state.clone();
                                async move {
                                    Ok::<_, Infallible>(handle_request(req, peer, &state).await)
                                }
                            });
                            let conn = hyper::server::conn::http1::Builder::new()
                                .keep_alive(false)
                                .serve_connection(TokioIo::new(stream), service)
                                .with_upgrades();
                            tokio::pin!(conn);
                            tokio::select! {
                                _ = &mut conn => {}
                                _ = conn_shutdown.changed() => {
                                    conn.as_mut().graceful_shutdown();
                                    let _ = conn.await;
                                }
                            }
                        });
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            state,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn relay_addr(&self) -> Option<SocketAddr> {
        self.state.relay.as_ref().map(RelayServer::local_addr)
    }

    pub fn relay_url(&self) -> Option<String> {
        effective_iroh_relay_url(&self.state)
    }

    pub fn relay(&self) -> Option<&RelayServer> {
        self.state.relay.as_ref()
    }

    pub fn store(&self) -> &Arc<AccountStore> {
        &self.state.store
    }

    pub fn control_hub(&self) -> &Arc<ControlHub> {
        &self.state.control_hub
    }

    pub fn config(&self) -> &ServerConfig {
        &self.state.config
    }

    pub async fn shutdown(self) {
        let _ = self.state.shutdown_tx.send(true);
        let _ = self.task.await;
        if let Some(relay) = self.state.relay.as_ref() {
            relay.shutdown().await;
        }
    }
}

async fn handle_request(
    request: Request<Incoming>,
    peer: SocketAddr,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let peer_ip = peer.ip().to_string();

    // Handle WebSocket upgrade before consuming request parts.
    if path == "/api/v1/host/control/ws" {
        if method == Method::GET {
            return handle_host_control_ws(request, state).await;
        }
        return with_cors(error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method not allowed.",
        ));
    }

    // Handle CORS preflight on all API endpoints.
    if method == Method::OPTIONS && (path.starts_with("/api/") || path == "/health") {
        return cors_preflight_response();
    }

    let (parts, body) = request.into_parts();
    let query = parts.uri.query();

    // Static PWA assets (no CORS rewrite needed).
    match (method.clone(), path.as_str()) {
        (Method::GET, "/") | (Method::GET, "/index.html") => {
            return static_response(WEB_INDEX_HTML, "text/html; charset=utf-8");
        }
        (Method::GET, "/app.css") => {
            return static_response(WEB_APP_CSS, "text/css; charset=utf-8");
        }
        (Method::GET, "/app.js") => {
            return static_response(WEB_APP_JS, "application/javascript; charset=utf-8");
        }
        (Method::GET, "/manifest.webmanifest") => {
            return static_response(WEB_MANIFEST, "application/manifest+json; charset=utf-8");
        }
        (Method::GET, "/icon.svg") => {
            return static_response(WEB_ICON_SVG, "image/svg+xml");
        }
        (Method::HEAD, "/")
        | (Method::HEAD, "/index.html")
        | (Method::HEAD, "/app.css")
        | (Method::HEAD, "/app.js")
        | (Method::HEAD, "/manifest.webmanifest")
        | (Method::HEAD, "/icon.svg") => {
            let content_type = match path.as_str() {
                "/" | "/index.html" => "text/html; charset=utf-8",
                "/app.css" => "text/css; charset=utf-8",
                "/app.js" => "application/javascript; charset=utf-8",
                "/manifest.webmanifest" => "application/manifest+json; charset=utf-8",
                "/icon.svg" => "image/svg+xml",
                _ => "application/octet-stream",
            };
            let mut resp = empty_response(StatusCode::OK);
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            return resp;
        }
        (_, "/")
        | (_, "/index.html")
        | (_, "/app.css")
        | (_, "/app.js")
        | (_, "/manifest.webmanifest")
        | (_, "/icon.svg") => {
            return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
        }
        _ => {}
    }

    let response =
        dispatch_api_request(&method, &path, query, &parts.headers, body, &peer_ip, state).await;
    with_cors(response)
}

async fn dispatch_api_request(
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let store = &state.store;

    match (method, path) {
        // Health & Relay discovery
        (&Method::GET, "/health") => json_response(
            StatusCode::OK,
            &HealthResponse {
                status: "ok".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                registration_mode: Some(state.config.registration_mode.as_str().to_owned()),
                relay_enabled: effective_iroh_relay_url(state).is_some(),
            },
        ),
        (&Method::GET, "/api/v1/relay/info") => {
            let info = match effective_iroh_relay_url(state) {
                Some(url) => RelayInfoResponse {
                    enabled: true,
                    mode: "iroh".to_owned(),
                    relay_addr: Some(url.clone()),
                    iroh_relay_url: Some(url),
                },
                None => RelayInfoResponse {
                    enabled: false,
                    mode: "disabled".to_owned(),
                    relay_addr: None,
                    iroh_relay_url: None,
                },
            };
            json_response(StatusCode::OK, &info)
        }

        // Auth & Security
        (&Method::POST, "/api/v1/auth/register") => {
            let payload: RegisterRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store
                .register_with_options(
                    &payload.username,
                    &payload.password,
                    payload.display_name.as_deref(),
                    state.config.registration_mode,
                    payload.invite_code.as_deref(),
                    payload.device_label.as_deref(),
                    Some(peer_ip),
                )
                .await
            {
                Ok(session) => json_response(StatusCode::CREATED, &session),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/login") => {
            let payload: LoginRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store
                .login_with_options(
                    &payload.username,
                    &payload.password,
                    payload.totp_code.as_deref(),
                    payload.device_label.as_deref(),
                    Some(peer_ip),
                )
                .await
            {
                Ok(session) => json_response(StatusCode::OK, &session),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/logout") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.logout(token).await {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::GET, "/api/v1/auth/me") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.authenticate(token).await {
                Ok(user) => json_response(StatusCode::OK, &MeResponse { user }),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/password") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: ChangePasswordRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store
                .change_password(token, &payload.current_password, &payload.new_password)
                .await
            {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::GET, "/api/v1/auth/sessions") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.list_sessions(token).await {
                Ok(sessions) => json_response(StatusCode::OK, &SessionsResponse { sessions }),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/2fa/setup") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.setup_totp(token).await {
                Ok(resp) => json_response(StatusCode::OK, &resp),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/2fa/enable") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: TotpCodeRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store.enable_totp(token, &payload.code).await {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/auth/2fa/disable") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: TotpDisableRequest = match read_json_or_default(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store
                .disable_totp(token, payload.password.as_deref(), payload.code.as_deref())
                .await
            {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }

        // Admin registration invites
        (&Method::GET, "/api/v1/admin/invites") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.list_registration_invites(token).await {
                Ok(invites) => {
                    json_response(StatusCode::OK, &RegistrationInvitesResponse { invites })
                }
                Err(err) => store_error_response(err),
            }
        }
        (&Method::POST, "/api/v1/admin/invites") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: CreateRegistrationInviteRequest = match read_json_or_default(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store.create_registration_invite(token, payload).await {
                Ok(invite) => {
                    json_response(StatusCode::CREATED, &RegistrationInviteResponse { invite })
                }
                Err(err) => store_error_response(err),
            }
        }

        // Devices top-level routes
        (&Method::POST, "/api/v1/devices/heartbeat") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: DeviceHeartbeat = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let user = match store.authenticate(token).await {
                Ok(u) => u,
                Err(err) => return store_error_response(err),
            };
            match store.heartbeat(token, payload).await {
                Ok(mut device) => {
                    apply_control_status(&state.control_hub, &user.id, &mut device);
                    json_response(StatusCode::OK, &DeviceResponse { device })
                }
                Err(err) => store_error_response(err),
            }
        }
        (&Method::GET, "/api/v1/devices") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let user = match store.authenticate(token).await {
                Ok(u) => u,
                Err(err) => return store_error_response(err),
            };
            match store.list_devices(token).await {
                Ok(mut devices) => {
                    for device in &mut devices {
                        apply_control_status(&state.control_hub, &user.id, device);
                    }
                    json_response(StatusCode::OK, &DevicesResponse { devices })
                }
                Err(err) => store_error_response(err),
            }
        }

        // Audit log query
        (&Method::GET, "/api/v1/audit") => {
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let device_id_filter = parse_query_param(query, "device_id");
            let limit = parse_query_param(query, "limit")
                .and_then(|raw| raw.parse::<u32>().ok())
                .unwrap_or(DEFAULT_AUDIT_LIMIT);
            match store
                .list_audit_logs(token, device_id_filter.as_deref(), limit)
                .await
            {
                Ok(logs) => json_response(StatusCode::OK, &AuditLogsResponse { logs }),
                Err(err) => store_error_response(err),
            }
        }

        // Public STUN / Cloudflare Realtime TURN ICE server issuance
        (&Method::GET, "/api/v1/webrtc/ice-servers") => {
            handle_webrtc_ice_servers(headers, query, state).await
        }

        // Hardened WebRTC signaling (WS-relayed to Host or direct LAN fallback)
        (&Method::POST, "/api/v1/webrtc/offer") => {
            handle_webrtc_offer_proxy(headers, body, peer_ip, state).await
        }

        // Parameterized sub-routes
        (_, p) if p.starts_with("/api/v1/auth/sessions/") => {
            handle_auth_session_subroute(
                method,
                &p["/api/v1/auth/sessions/".len()..],
                headers,
                peer_ip,
                state,
            )
            .await
        }
        (_, p) if p.starts_with("/api/v1/admin/invites/") => {
            handle_admin_invite_subroute(
                method,
                &p["/api/v1/admin/invites/".len()..],
                headers,
                state,
            )
            .await
        }
        (_, p) if p.starts_with("/api/v1/guest/") => {
            handle_guest_public_subroute(method, &p["/api/v1/guest/".len()..], peer_ip, state).await
        }
        (_, p) if p.starts_with("/api/v1/devices/") => {
            handle_device_subroute(
                method,
                &p["/api/v1/devices/".len()..],
                headers,
                body,
                peer_ip,
                state,
            )
            .await
        }

        // Known fixed routes with wrong method -> 405
        (_, "/health")
        | (_, "/api/v1/relay/info")
        | (_, "/api/v1/auth/register")
        | (_, "/api/v1/auth/login")
        | (_, "/api/v1/auth/logout")
        | (_, "/api/v1/auth/me")
        | (_, "/api/v1/auth/password")
        | (_, "/api/v1/auth/sessions")
        | (_, "/api/v1/auth/2fa/setup")
        | (_, "/api/v1/auth/2fa/enable")
        | (_, "/api/v1/auth/2fa/disable")
        | (_, "/api/v1/admin/invites")
        | (_, "/api/v1/devices/heartbeat")
        | (_, "/api/v1/devices")
        | (_, "/api/v1/audit")
        | (_, "/api/v1/webrtc/ice-servers")
        | (_, "/api/v1/webrtc/offer") => {
            error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.")
        }
        _ => error_response(StatusCode::NOT_FOUND, "Not found."),
    }
}

async fn handle_host_control_ws(
    request: Request<Incoming>,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let query = request.uri().query();
    let Some(device_id) = parse_query_param(query, "device_id") else {
        return with_cors(error_response(
            StatusCode::BAD_REQUEST,
            "Missing required query parameter `device_id`.",
        ));
    };

    let token = match bearer_token(request.headers()) {
        Ok(t) => t.to_owned(),
        Err(resp) => return with_cors(resp),
    };

    let (user, _device) = match state.store.get_owned_device(&token, &device_id).await {
        Ok(pair) => pair,
        Err(err) => return with_cors(store_error_response(err)),
    };

    let accept_key = match validate_websocket_upgrade_headers(request.headers()) {
        Ok(key) => key,
        Err(msg) => return with_cors(error_response(StatusCode::BAD_REQUEST, msg)),
    };

    let on_upgrade = hyper::upgrade::on(request);
    let hub = state.control_hub.clone();
    let shutdown_rx = state.shutdown_tx.subscribe();
    let owner_user_id = user.id;
    let owner_username = user.username;
    tokio::spawn(async move {
        if let Ok(upgraded) = on_upgrade.await {
            run_host_ws_connection(
                upgraded,
                hub,
                owner_user_id,
                owner_username,
                device_id,
                shutdown_rx,
            )
            .await;
        }
    });

    let mut response = empty_response(StatusCode::SWITCHING_PROTOCOLS);
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(val) = HeaderValue::from_str(&accept_key) {
        headers.insert(SEC_WEBSOCKET_ACCEPT, val);
    }
    response
}

async fn handle_auth_session_subroute(
    method: &Method,
    tail: &str,
    headers: &HeaderMap,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    if tail.is_empty() || tail.contains('/') {
        return error_response(StatusCode::NOT_FOUND, "Session endpoint not found.");
    }
    if method != Method::DELETE {
        return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
    }
    let Some(session_id) = decode_path_segment(tail) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid session ID encoding.");
    };
    let token = match bearer_token(headers) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let user = match state.store.authenticate(token).await {
        Ok(u) => u,
        Err(err) => return store_error_response(err),
    };
    match state.store.revoke_session(token, &session_id).await {
        Ok(()) => {
            let _ = state
                .store
                .record_audit_log(NewAuditLog {
                    user_id: Some(user.id),
                    owner_user_id: None,
                    actor_username: Some(user.username),
                    device_id: None,
                    event_type: "session_revoked".to_owned(),
                    source_ip: Some(peer_ip.to_owned()),
                    protocol: Some("http".to_owned()),
                    duration_ms: None,
                    details: Some(serde_json::json!({ "session_id": session_id })),
                })
                .await;
            empty_response(StatusCode::NO_CONTENT)
        }
        Err(err) => store_error_response(err),
    }
}

async fn handle_admin_invite_subroute(
    method: &Method,
    tail: &str,
    headers: &HeaderMap,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    if tail.is_empty() || tail.contains('/') {
        return error_response(StatusCode::NOT_FOUND, "Admin invite endpoint not found.");
    }
    if method != Method::DELETE {
        return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
    }
    let Some(invite_id) = decode_path_segment(tail) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid invite ID encoding.");
    };
    let token = match bearer_token(headers) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    match state
        .store
        .revoke_registration_invite(token, &invite_id)
        .await
    {
        Ok(()) => empty_response(StatusCode::NO_CONTENT),
        Err(err) => store_error_response(err),
    }
}

async fn handle_guest_public_subroute(
    method: &Method,
    tail: &str,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let segments: Vec<&str> = tail.split('/').collect();
    match segments.as_slice() {
        [encoded_code] if !encoded_code.is_empty() => {
            if method != Method::GET {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            let Some(code) = decode_path_segment(encoded_code) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid guest code encoding.");
            };
            match state.store.get_guest_invite_public(&code).await {
                Ok(info) => json_response(StatusCode::OK, &info),
                Err(err) => store_error_response(err),
            }
        }
        [encoded_code, "redeem"] if !encoded_code.is_empty() => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            let Some(code) = decode_path_segment(encoded_code) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid guest code encoding.");
            };
            match state.store.redeem_guest_invite(&code, Some(peer_ip)).await {
                Ok(resp) => json_response(StatusCode::OK, &resp),
                Err(err) => store_error_response(err),
            }
        }
        _ => error_response(StatusCode::NOT_FOUND, "Guest invite endpoint not found."),
    }
}

async fn handle_device_subroute(
    method: &Method,
    tail: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let segments: Vec<&str> = tail.split('/').collect();
    let Some(first) = segments.first().copied().filter(|s| !s.is_empty()) else {
        return error_response(StatusCode::NOT_FOUND, "Device endpoint not found.");
    };
    let Some(device_id) = decode_path_segment(first) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid device ID encoding.");
    };

    match segments.as_slice() {
        [_] => match method {
            &Method::PATCH => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                let payload: UpdateDeviceRequest = match read_json(body).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                let user = match state.store.authenticate(token).await {
                    Ok(u) => u,
                    Err(err) => return store_error_response(err),
                };
                match state.store.update_device(token, &device_id, payload).await {
                    Ok(mut device) => {
                        apply_control_status(&state.control_hub, &user.id, &mut device);
                        json_response(StatusCode::OK, &DeviceResponse { device })
                    }
                    Err(err) => store_error_response(err),
                }
            }
            &Method::DELETE => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                match state.store.delete_device(token, &device_id).await {
                    Ok(()) => empty_response(StatusCode::NO_CONTENT),
                    Err(err) => store_error_response(err),
                }
            }
            _ => error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed."),
        },
        [_, "commands"] => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            handle_device_command(&device_id, headers, body, peer_ip, state).await
        }
        [_, "wol"] => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            handle_device_wol(&device_id, headers, body, peer_ip, state).await
        }
        [_, "approval"] => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            handle_device_approval(&device_id, headers, body, peer_ip, state).await
        }
        [_, "shares"] => match method {
            &Method::GET => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                match state.store.list_device_shares(token, &device_id).await {
                    Ok(shares) => json_response(StatusCode::OK, &DeviceSharesResponse { shares }),
                    Err(err) => store_error_response(err),
                }
            }
            &Method::POST => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                let payload: CreateDeviceShareRequest = match read_json(body).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                match state
                    .store
                    .create_device_share(token, &device_id, payload)
                    .await
                {
                    Ok(share) => json_response(StatusCode::CREATED, &DeviceShareResponse { share }),
                    Err(err) => store_error_response(err),
                }
            }
            _ => error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed."),
        },
        [_, "shares", encoded_grantee] if !encoded_grantee.is_empty() => {
            if method != Method::DELETE {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            let Some(grantee_user_id) = decode_path_segment(encoded_grantee) else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid grantee user ID encoding.",
                );
            };
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match state
                .store
                .revoke_device_share(token, &device_id, &grantee_user_id)
                .await
            {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        [_, "guest-invites"] => match method {
            &Method::GET => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                match state.store.list_guest_invites(token, &device_id).await {
                    Ok(invites) => json_response(StatusCode::OK, &GuestInvitesResponse { invites }),
                    Err(err) => store_error_response(err),
                }
            }
            &Method::POST => {
                let token = match bearer_token(headers) {
                    Ok(t) => t,
                    Err(resp) => return resp,
                };
                let payload: CreateGuestInviteRequest = match read_json_or_default(body).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                match state
                    .store
                    .create_guest_invite(token, &device_id, payload)
                    .await
                {
                    Ok(invite) => {
                        json_response(StatusCode::CREATED, &GuestInviteResponse { invite })
                    }
                    Err(err) => store_error_response(err),
                }
            }
            _ => error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed."),
        },
        [_, "guest-invites", encoded_invite_id] if !encoded_invite_id.is_empty() => {
            if method != Method::DELETE {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            let Some(invite_id) = decode_path_segment(encoded_invite_id) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid invite ID encoding.");
            };
            let token = match bearer_token(headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match state
                .store
                .revoke_guest_invite(token, &device_id, &invite_id)
                .await
            {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        [_, "audit"] => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            handle_record_device_audit(&device_id, headers, body, peer_ip, state).await
        }
        [_, "relay-ticket"] => {
            if method != Method::POST {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
            }
            handle_device_relay_ticket(&device_id, headers, body, peer_ip, state).await
        }
        _ => error_response(StatusCode::NOT_FOUND, "Device endpoint not found."),
    }
}

async fn handle_device_command(
    device_id: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let token = match bearer_token(headers) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let command: ServerToHostCommand = match read_json(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match &command {
        ServerToHostCommand::RequestApproval { .. }
        | ServerToHostCommand::RequestRelaySession { .. }
        | ServerToHostCommand::WebRtcOffer { .. } => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Server-internal commands cannot be sent directly via /commands.",
            );
        }
        ServerToHostCommand::SendWol { .. } => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Use POST /api/v1/devices/{id}/wol to send Wake-on-LAN packets.",
            );
        }
        _ => {}
    }
    let (user, _device) = match state.store.get_owned_device(token, device_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };

    let command_name = command_type_name(&command);
    let result = state
        .control_hub
        .send_command(&user.id, device_id, command, DEFAULT_COMMAND_TIMEOUT)
        .await;

    match result {
        Ok(reply) => {
            let _ = state
                .store
                .record_audit_log(NewAuditLog {
                    user_id: Some(user.id.clone()),
                    owner_user_id: Some(user.id),
                    actor_username: Some(user.username),
                    device_id: Some(device_id.to_owned()),
                    event_type: "remote_command".to_owned(),
                    source_ip: Some(peer_ip.to_owned()),
                    protocol: Some("ws".to_owned()),
                    duration_ms: None,
                    details: Some(serde_json::json!({
                        "command": command_name,
                        "ok": reply.ok,
                        "message": reply.message,
                    })),
                })
                .await;
            json_response(StatusCode::OK, &reply)
        }
        Err(err) => control_hub_error_response(err),
    }
}

async fn handle_device_wol(
    device_id: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let token = match bearer_token(headers) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let payload: WolRequest = match read_json_or_default(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let (user, device) = match state.store.get_owned_device(token, device_id).await {
        Ok(pair) => pair,
        Err(err) => return store_error_response(err),
    };

    let raw_mac = payload
        .mac_address
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            device
                .mac_address
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let Some(raw_mac) = raw_mac else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "No MAC address configured on this device or provided in the Wake-on-LAN request.",
        );
    };
    let mac = match parse_mac_address(raw_mac) {
        Ok(m) => m,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };
    let mac_formatted = format_mac_address(mac);

    let target_addr = match resolve_wol_broadcast_addr(payload.broadcast_addr.as_deref()) {
        Ok(addr) => addr,
        Err(msg) => {
            let status = if msg.contains("private/VPN") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            return error_response(status, msg);
        }
    };

    let explicit_relay = payload
        .relay_via_device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut direct_ok = false;
    let mut delegated_via: Option<String> = None;
    let mut last_error: Option<String> = None;

    if let Some(relay_id) = explicit_relay {
        let Some(delegate) =
            state
                .control_hub
                .find_wol_delegate(&user.id, device_id, Some(relay_id))
        else {
            return error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Requested Wake-on-LAN relay host is offline or not owned by your account.",
            );
        };
        let cmd = ServerToHostCommand::SendWol {
            mac_address: mac_formatted.clone(),
            broadcast_addr: payload.broadcast_addr.clone(),
        };
        match state
            .control_hub
            .send_command(&user.id, &delegate, cmd, DEFAULT_COMMAND_TIMEOUT)
            .await
        {
            Ok(reply) if reply.ok => {
                delegated_via = Some(delegate);
            }
            Ok(reply) => {
                return error_response(
                    StatusCode::BAD_GATEWAY,
                    reply
                        .message
                        .unwrap_or_else(|| "Peer host failed to send Wake-on-LAN packet.".into()),
                );
            }
            Err(err) => return control_hub_error_response(err),
        }
    } else {
        match send_wol_udp_packet(mac, target_addr).await {
            Ok(()) => direct_ok = true,
            Err(err) => last_error = Some(err),
        }

        if let Some(delegate) = state
            .control_hub
            .find_wol_delegate(&user.id, device_id, None)
        {
            let cmd = ServerToHostCommand::SendWol {
                mac_address: mac_formatted.clone(),
                broadcast_addr: payload.broadcast_addr.clone(),
            };
            if let Ok(reply) = state
                .control_hub
                .send_command(&user.id, &delegate, cmd, DEFAULT_COMMAND_TIMEOUT)
                .await
                && reply.ok
            {
                delegated_via = Some(delegate);
            }
        }
    }

    if !direct_ok && delegated_via.is_none() {
        return error_response(
            StatusCode::BAD_GATEWAY,
            last_error.unwrap_or_else(|| "Could not send Wake-on-LAN packet.".into()),
        );
    }

    let via = match (direct_ok, delegated_via.as_deref()) {
        (true, Some(peer_id)) => format!("direct+peer:{peer_id}"),
        (false, Some(peer_id)) => format!("peer:{peer_id}"),
        (true, None) => "direct".to_owned(),
        (false, None) => unreachable!(),
    };

    let _ = state
        .store
        .record_audit_log(NewAuditLog {
            user_id: Some(user.id.clone()),
            owner_user_id: Some(user.id),
            actor_username: Some(user.username),
            device_id: Some(device_id.to_owned()),
            event_type: "wol_sent".to_owned(),
            source_ip: Some(peer_ip.to_owned()),
            protocol: Some("udp".to_owned()),
            duration_ms: None,
            details: Some(serde_json::json!({
                "mac_address": mac_formatted,
                "target": target_addr.to_string(),
                "via": via,
            })),
        })
        .await;

    json_response(
        StatusCode::OK,
        &WolResponse {
            sent: true,
            mac_address: mac_formatted,
            via,
        },
    )
}

async fn handle_device_approval(
    device_id: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let payload: HostApprovalRequest = match read_json_or_default(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let guest_token = extract_guest_token(payload.guest_token.as_deref(), headers);
    let (grant, actor_key) =
        match authorize_bearer_or_guest(headers, guest_token, Some(device_id), None, state).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };

    if grant.access_role == ACCESS_ROLE_OWNER || !grant.require_approval {
        state.control_hub.record_approval_grant(
            &grant.owner_user_id,
            device_id,
            &actor_key,
            APPROVAL_GRANT_TTL,
        );
        return json_response(
            StatusCode::OK,
            &HostApprovalResponse {
                approved: true,
                reason: Some("Approval not required.".to_owned()),
            },
        );
    }

    let viewer_label = payload
        .viewer_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| grant.actor_username.clone())
        .unwrap_or_else(|| "Viewer".to_owned());
    let permission = if grant.view_only {
        PERM_VIEW_ONLY.to_owned()
    } else {
        PERM_CONTROL.to_owned()
    };

    match state
        .control_hub
        .request_approval(
            &grant.owner_user_id,
            device_id,
            viewer_label.clone(),
            permission,
            Some(peer_ip.to_owned()),
            DEFAULT_APPROVAL_TIMEOUT,
        )
        .await
    {
        Ok(reply) => {
            if reply.approved {
                state.control_hub.record_approval_grant(
                    &grant.owner_user_id,
                    device_id,
                    &actor_key,
                    APPROVAL_GRANT_TTL,
                );
            }
            let _ = state
                .store
                .record_audit_log(NewAuditLog {
                    user_id: grant.actor_user_id.clone(),
                    owner_user_id: Some(grant.owner_user_id.clone()),
                    actor_username: grant.actor_username,
                    device_id: Some(device_id.to_owned()),
                    event_type: "host_approval".to_owned(),
                    source_ip: Some(peer_ip.to_owned()),
                    protocol: Some("ws".to_owned()),
                    duration_ms: None,
                    details: Some(serde_json::json!({
                        "approved": reply.approved,
                        "reason": reply.reason,
                        "viewer_label": viewer_label,
                        "access_role": grant.access_role,
                    })),
                })
                .await;
            json_response(StatusCode::OK, &reply)
        }
        Err(err) => control_hub_error_response(err),
    }
}

async fn handle_record_device_audit(
    device_id: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let token = match bearer_token(headers) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let payload: RecordAuditEventRequest = match read_json(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let grant = match state.store.authorize_device_access(token, device_id).await {
        Ok(g) => g,
        Err(err) => return store_error_response(err),
    };
    match state
        .store
        .record_audit_log(NewAuditLog {
            user_id: grant.actor_user_id,
            owner_user_id: Some(grant.owner_user_id),
            actor_username: grant.actor_username,
            device_id: Some(device_id.to_owned()),
            event_type: payload.event_type,
            source_ip: Some(peer_ip.to_owned()),
            protocol: payload.protocol,
            duration_ms: payload.duration_ms,
            details: payload.details,
        })
        .await
    {
        Ok(record) => json_response(StatusCode::CREATED, &record),
        Err(err) => store_error_response(err),
    }
}

async fn handle_device_relay_ticket(
    device_id: &str,
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let payload: RelayTicketRequest = match read_json_or_default(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let guest_token = extract_guest_token(payload.guest_token.as_deref(), headers);
    let (grant, actor_key) =
        match authorize_bearer_or_guest(headers, guest_token, Some(device_id), None, state).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };

    if let Err(resp) = enforce_host_approval_if_required(&grant, &actor_key, peer_ip, state).await {
        return resp;
    }

    let snapshot = state
        .control_hub
        .latest_snapshot(&grant.owner_user_id, device_id);
    let server_relay_url = effective_iroh_relay_url(state);

    let iroh_endpoint_id = snapshot
        .as_ref()
        .and_then(|s| s.iroh_endpoint_id.clone())
        .or_else(|| grant.device.iroh_endpoint_id.clone());
    let iroh_relay_url = snapshot
        .as_ref()
        .and_then(|s| s.iroh_relay_url.clone())
        .or_else(|| grant.device.iroh_relay_url.clone())
        .or(server_relay_url);

    if iroh_endpoint_id.is_none() && iroh_relay_url.is_none() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Target device has not published an iroh endpoint ID and no iroh relay is configured.",
        );
    }

    let mut direct_addrs = grant.device.iroh_direct_addrs.clone();
    if let Some(snap) = snapshot.as_ref() {
        for addr in &snap.iroh_direct_addrs {
            if !direct_addrs.contains(addr) {
                direct_addrs.push(addr.clone());
            }
        }
    }

    let mut host_candidates = Vec::new();
    if let Some(addr) = grant.device.host_address.clone() {
        host_candidates.push(addr);
    }
    if let Some(snap) = snapshot.as_ref()
        && let Some(addr) = snap.host_address.as_ref()
        && !host_candidates.contains(addr)
    {
        host_candidates.push(addr.clone());
    }

    let session_id = generate_hex_id();
    let expires_at_unix_ms = unix_now_ms().saturating_add(RELAY_TICKET_TTL_MS);
    let relay_addr = iroh_relay_url.clone().unwrap_or_default();

    let host_notified = state.control_hub.notify_host(
        &grant.owner_user_id,
        device_id,
        ServerToHostCommand::RequestRelaySession {
            session_id: session_id.clone(),
            relay_addr: relay_addr.clone(),
            host_ticket: String::new(),
            peer_candidates: payload.viewer_candidates.clone(),
            expires_at_unix_ms,
        },
    );

    // Strip raw host pairing code for non-owner view_only grants so they cannot bypass
    // view_only enforcement by dialing an unrestricted direct QUIC/iroh endpoint.
    let pairing_code = if grant.access_role == ACCESS_ROLE_OWNER || !grant.view_only {
        grant.host_pairing_code.clone()
    } else {
        None
    };

    let _ = state
        .store
        .record_audit_log(NewAuditLog {
            user_id: grant.actor_user_id,
            owner_user_id: Some(grant.owner_user_id),
            actor_username: grant.actor_username,
            device_id: Some(device_id.to_owned()),
            event_type: "relay_ticket_issued".to_owned(),
            source_ip: Some(peer_ip.to_owned()),
            protocol: Some("iroh".to_owned()),
            duration_ms: None,
            details: Some(serde_json::json!({
                "session_id": session_id,
                "host_notified": host_notified,
                "access_role": grant.access_role,
                "iroh_endpoint_present": iroh_endpoint_id.is_some(),
                "iroh_relay_url": iroh_relay_url,
            })),
        })
        .await;

    json_response(
        StatusCode::OK,
        &RelayTicketResponse {
            session_id,
            device_id: device_id.to_owned(),
            relay_addr,
            viewer_ticket: String::new(),
            host_notified,
            host_candidates,
            expires_at_unix_ms,
            iroh_endpoint_id,
            iroh_relay_url,
            direct_addrs,
            pairing_code,
            view_only: grant.view_only,
        },
    )
}

async fn handle_webrtc_ice_servers(
    headers: &HeaderMap,
    query: Option<&str>,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let query_guest_token = parse_query_param(query, "guest_token");
    let guest_token = extract_guest_token(query_guest_token.as_deref(), headers);
    let bearer = match optional_bearer_token(headers) {
        Ok(b) => b,
        Err(resp) => return resp,
    };

    let subject = if let Some(gt) = guest_token {
        if let Err(err) = state.store.authorize_guest_token(gt, None, None).await {
            return store_error_response(err);
        }
        "guest".to_owned()
    } else if let Some(tok) = bearer {
        match state.store.authenticate(tok).await {
            Ok(user) => user.username,
            Err(err) => return store_error_response(err),
        }
    } else if !state.config.allow_anonymous_webrtc_proxy {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required for WebRTC ICE servers (provide Authorization Bearer token or guest_token).",
        );
    } else {
        "anon".to_owned()
    };

    let ice_servers = state.turn.get_ice_servers_for_subject(&subject).await;
    json_response(StatusCode::OK, &WebRtcIceServersResponse { ice_servers })
}

async fn handle_webrtc_offer_proxy(
    headers: &HeaderMap,
    body: Incoming,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> Response<Full<Bytes>> {
    let payload: WebRtcProxyOfferRequest = match read_json(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let guest_token = extract_guest_token(payload.guest_token.as_deref(), headers);
    let bearer = match optional_bearer_token(headers) {
        Ok(b) => b,
        Err(resp) => return resp,
    };

    // Enforce authentication by default unless explicitly opted out via server config.
    if guest_token.is_none() && bearer.is_none() && !state.config.allow_anonymous_webrtc_proxy {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Authentication required for WebRTC signaling proxy (provide Authorization Bearer token or guest_token).",
        );
    }

    let trimmed_address = payload.address.trim();
    let trimmed_device_id = payload
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // When routing by raw address (without an explicit device_id or guest_token), always enforce
    // SSRF IP/port validation upfront before touching the store.
    let explicit_target_addr = if !trimmed_address.is_empty() {
        match resolve_allowed_host_addr(trimmed_address, payload.signaling_port) {
            Ok(addr) => Some(addr),
            Err(resp) => return resp,
        }
    } else {
        None
    };

    // Authorize caller against target device / host_address whenever credentials are provided.
    let authorized: Option<(DeviceAccessGrant, String)> = if let Some(gt) = guest_token {
        let addr_filter = (!trimmed_address.is_empty()).then_some(trimmed_address);
        match state
            .store
            .authorize_guest_token(gt, trimmed_device_id, addr_filter)
            .await
        {
            Ok(grant) => Some((grant, format!("guest:{gt}"))),
            Err(err) => return store_error_response(err),
        }
    } else if let Some(tok) = bearer {
        let grant = if let Some(device_id) = trimmed_device_id {
            match state.store.authorize_device_access(tok, device_id).await {
                Ok(g) => g,
                Err(err) => return store_error_response(err),
            }
        } else if !trimmed_address.is_empty() {
            match state
                .store
                .authorize_host_address_access(tok, trimmed_address)
                .await
            {
                Ok(g) => g,
                Err(err) => return store_error_response(err),
            }
        } else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Target device_id or host address is required.",
            );
        };
        let actor_key = format!(
            "user:{}",
            grant.actor_user_id.as_deref().unwrap_or("unknown")
        );
        Some((grant, actor_key))
    } else {
        None
    };

    // Enforce strict IPv4 + signaling port pinning whenever an explicit address or signaling_port
    // was supplied by the caller so a guest/shared/bearer caller cannot pivot to another port.
    if let Some((ref grant, _)) = authorized {
        if let Some(target_addr) = explicit_target_addr {
            let expected_signaling = grant
                .device
                .host_address
                .as_deref()
                .and_then(expected_signaling_addr_for_host);
            if expected_signaling != Some(target_addr) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Target host address or signaling port does not match the authorized device.",
                );
            }
        } else if payload.signaling_port.is_some() {
            return error_response(
                StatusCode::FORBIDDEN,
                "Signaling port override is not allowed without matching host address.",
            );
        }
    }

    // Enforce host-side approval for non-owner viewers when require_approval is enabled.
    if let Some((ref grant, ref actor_key)) = authorized
        && let Err(resp) = enforce_host_approval_if_required(grant, actor_key, peer_ip, state).await
    {
        return resp;
    }

    let force_view_only = authorized.as_ref().is_some_and(|(g, _)| g.view_only);
    let forward_code = if !payload.code.trim().is_empty() {
        payload.code
    } else {
        authorized
            .as_ref()
            .and_then(|(g, _)| g.host_pairing_code.clone())
            .unwrap_or_default()
    };

    // Preferred path for public/cloud servers: relay WebRTC Offer + generated ICE servers to the
    // Host over its persistent ControlHub WebSocket connection (no LAN/VPN needed between Server
    // and Host!).
    if let Some((ref grant, _)) = authorized
        && state
            .control_hub
            .is_connected(&grant.owner_user_id, &grant.device.device_id)
    {
        let ice_servers = state.turn.get_ice_servers().await;
        let ws_cmd = ServerToHostCommand::WebRtcOffer {
            offer_sdp: payload.sdp.clone(),
            pairing_code: forward_code.clone(),
            width: payload.width,
            height: payload.height,
            max_fps: payload.max_fps,
            codec: payload.codec.clone(),
            bitrate_mbps: payload.bitrate_mbps,
            view_only: force_view_only,
            ice_servers,
        };
        match state
            .control_hub
            .send_webrtc_offer(
                &grant.owner_user_id,
                &grant.device.device_id,
                ws_cmd,
                WEBRTC_WS_OFFER_TIMEOUT,
            )
            .await
        {
            Ok(answer) => {
                if answer.ok
                    && let Some(answer_sdp) = answer.answer_sdp
                {
                    let can_control = if force_view_only {
                        false
                    } else {
                        answer.can_control.unwrap_or(false)
                    };
                    let width_u16 = answer
                        .width
                        .and_then(|v| u16::try_from(v).ok())
                        .unwrap_or(0);
                    let height_u16 = answer
                        .height
                        .and_then(|v| u16::try_from(v).ok())
                        .unwrap_or(0);
                    let response_body = WebRtcOfferResponse {
                        sdp: answer_sdp,
                        format: WebRtcOfferFormat {
                            codec: answer.codec.unwrap_or_else(|| "h264".to_owned()),
                            width: width_u16,
                            height: height_u16,
                            fps: answer.fps.unwrap_or(60),
                            hdr: answer.hdr.unwrap_or(false),
                        },
                        can_control,
                    };
                    let _ = state
                        .store
                        .record_audit_log(NewAuditLog {
                            user_id: grant.actor_user_id.clone(),
                            owner_user_id: Some(grant.owner_user_id.clone()),
                            actor_username: grant.actor_username.clone(),
                            device_id: Some(grant.device.device_id.clone()),
                            event_type: "session_connect".to_owned(),
                            source_ip: Some(peer_ip.to_owned()),
                            protocol: Some("webrtc".to_owned()),
                            duration_ms: None,
                            details: Some(serde_json::json!({
                                "access_role": grant.access_role,
                                "view_only": grant.view_only,
                                "signaling": "ws_relay",
                                "upstream_status": 200,
                            })),
                        })
                        .await;
                    return json_response(StatusCode::OK, &response_body);
                }

                let status = answer
                    .status_code
                    .and_then(|code| StatusCode::from_u16(code).ok())
                    .filter(|s| s.is_client_error() || s.is_server_error())
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                let _ = state
                    .store
                    .record_audit_log(NewAuditLog {
                        user_id: grant.actor_user_id.clone(),
                        owner_user_id: Some(grant.owner_user_id.clone()),
                        actor_username: grant.actor_username.clone(),
                        device_id: Some(grant.device.device_id.clone()),
                        event_type: "session_connect".to_owned(),
                        source_ip: Some(peer_ip.to_owned()),
                        protocol: Some("webrtc".to_owned()),
                        duration_ms: None,
                        details: Some(serde_json::json!({
                            "access_role": grant.access_role,
                            "view_only": grant.view_only,
                            "signaling": "ws_relay",
                            "upstream_status": status.as_u16(),
                        })),
                    })
                    .await;
                return error_response(
                    status,
                    answer
                        .error
                        .unwrap_or_else(|| "Host rejected WebRTC offer.".to_owned()),
                );
            }
            Err(ControlHubError::HostOffline) => {
                // Host disconnected mid-race; fall through to direct LAN HTTP fallback if available.
            }
            Err(err) => return control_hub_error_response(err),
        }
    }

    // Fallback path: direct LAN/VPN HTTP proxy to the host's local signaling listener.
    let target_addr = match explicit_target_addr {
        Some(addr) => addr,
        None => {
            let Some(host_addr) = authorized
                .as_ref()
                .and_then(|(g, _)| g.device.host_address.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Host control channel is offline and no direct LAN host address is available.",
                );
            };
            match resolve_allowed_host_addr(host_addr, None) {
                Ok(addr) => addr,
                Err(resp) => return resp,
            }
        }
    };

    let forward_payload = HostWebRtcOfferRequest {
        code: forward_code,
        sdp: payload.sdp,
        width: payload.width,
        height: payload.height,
        max_fps: payload.max_fps,
        codec: payload.codec,
        bitrate_mbps: payload.bitrate_mbps,
        view_only: force_view_only.then_some(true),
    };
    let forward_bytes = match serde_json::to_vec(&forward_payload) {
        Ok(bytes) => bytes,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not serialize WebRTC offer payload.",
            );
        }
    };

    let host_header = target_addr.to_string();
    let request = match Request::builder()
        .method(Method::POST)
        .uri("/api/webrtc/offer")
        .header(HOST, &host_header)
        .header(CONNECTION, "close")
        .header(CONTENT_TYPE, JSON_CONTENT_TYPE)
        .body(Full::new(Bytes::from(forward_bytes)))
    {
        Ok(req) => req,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not construct upstream signaling request.",
            );
        }
    };

    let proxy_result = timeout(PROXY_TIMEOUT, async move {
        let stream = TcpStream::connect(target_addr).await.map_err(|err| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Could not reach host signaling at {target_addr}: {err}"),
            )
        })?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|err| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("Host signaling HTTP handshake failed at {target_addr}: {err}"),
                    )
                })?;

        let send = async move {
            let response = sender.send_request(request).await.map_err(|err| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Host signaling request failed at {target_addr}: {err}"),
                )
            })?;
            let status = response.status();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static(JSON_CONTENT_TYPE));
            let collected = Limited::new(response.into_body(), MAX_PROXY_RESPONSE_BYTES)
                .collect()
                .await
                .map_err(|err| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("Could not read host signaling response: {err}"),
                    )
                })?;
            Ok::<_, (StatusCode, String)>((status, content_type, collected.to_bytes()))
        };

        let (resp_res, _conn_res) = tokio::join!(send, connection);
        resp_res
    })
    .await;

    match proxy_result {
        Ok(Ok((status, content_type, mut bytes))) => {
            // Enforce view_only permission in the returned signaling answer as well.
            if force_view_only
                && status.is_success()
                && let Ok(mut parsed) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(obj) = parsed.as_object_mut()
            {
                obj.insert("can_control".to_owned(), serde_json::Value::Bool(false));
                if let Ok(rewritten) = serde_json::to_vec(&parsed) {
                    bytes = Bytes::from(rewritten);
                }
            }

            if let Some((grant, _)) = authorized {
                let _ = state
                    .store
                    .record_audit_log(NewAuditLog {
                        user_id: grant.actor_user_id,
                        owner_user_id: Some(grant.owner_user_id),
                        actor_username: grant.actor_username,
                        device_id: Some(grant.device.device_id),
                        event_type: "session_connect".to_owned(),
                        source_ip: Some(peer_ip.to_owned()),
                        protocol: Some("webrtc".to_owned()),
                        duration_ms: None,
                        details: Some(serde_json::json!({
                            "access_role": grant.access_role,
                            "view_only": grant.view_only,
                            "upstream_status": status.as_u16(),
                        })),
                    })
                    .await;
            }

            let mut response = Response::new(Full::new(bytes));
            *response.status_mut() = status;
            response.headers_mut().insert(CONTENT_TYPE, content_type);
            response
        }
        Ok(Err((status, message))) => error_response(status, message),
        Err(_) => error_response(
            StatusCode::GATEWAY_TIMEOUT,
            format!("Host signaling request to {target_addr} timed out."),
        ),
    }
}

async fn enforce_host_approval_if_required(
    grant: &DeviceAccessGrant,
    actor_key: &str,
    peer_ip: &str,
    state: &Arc<ServerState>,
) -> std::result::Result<(), Response<Full<Bytes>>> {
    if !grant.require_approval || grant.access_role == ACCESS_ROLE_OWNER {
        return Ok(());
    }
    if state.control_hub.has_valid_approval_grant(
        &grant.owner_user_id,
        &grant.device.device_id,
        actor_key,
    ) {
        return Ok(());
    }

    let viewer_label = grant
        .actor_username
        .clone()
        .unwrap_or_else(|| "Viewer".to_owned());
    let permission = if grant.view_only {
        PERM_VIEW_ONLY.to_owned()
    } else {
        PERM_CONTROL.to_owned()
    };
    match state
        .control_hub
        .request_approval(
            &grant.owner_user_id,
            &grant.device.device_id,
            viewer_label,
            permission,
            Some(peer_ip.to_owned()),
            DEFAULT_APPROVAL_TIMEOUT,
        )
        .await
    {
        Ok(resp) if resp.approved => {
            state.control_hub.record_approval_grant(
                &grant.owner_user_id,
                &grant.device.device_id,
                actor_key,
                APPROVAL_GRANT_TTL,
            );
            Ok(())
        }
        Ok(resp) => Err(error_response(
            StatusCode::FORBIDDEN,
            resp.reason
                .unwrap_or_else(|| "Host denied the connection request.".to_owned()),
        )),
        Err(ControlHubError::HostOffline) => Err(error_response(
            StatusCode::FORBIDDEN,
            "Host approval is required before connecting, and the host control channel is offline.",
        )),
        Err(err) => Err(control_hub_error_response(err)),
    }
}

async fn authorize_bearer_or_guest(
    headers: &HeaderMap,
    guest_token: Option<&str>,
    device_id: Option<&str>,
    host_address: Option<&str>,
    state: &Arc<ServerState>,
) -> std::result::Result<(DeviceAccessGrant, String), Response<Full<Bytes>>> {
    if let Some(gt) = guest_token {
        let grant = state
            .store
            .authorize_guest_token(gt, device_id, host_address)
            .await
            .map_err(store_error_response)?;
        return Ok((grant, format!("guest:{gt}")));
    }
    let token = bearer_token(headers)?;
    let grant = if let Some(did) = device_id {
        state
            .store
            .authorize_device_access(token, did)
            .await
            .map_err(store_error_response)?
    } else if let Some(addr) = host_address {
        state
            .store
            .authorize_host_address_access(token, addr)
            .await
            .map_err(store_error_response)?
    } else {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Target device_id or host address is required.",
        ));
    };
    let actor_key = format!(
        "user:{}",
        grant.actor_user_id.as_deref().unwrap_or("unknown")
    );
    Ok((grant, actor_key))
}

fn effective_iroh_relay_url(state: &ServerState) -> Option<String> {
    state
        .config
        .iroh_relay_url
        .clone()
        .or_else(|| state.relay.as_ref().map(RelayServer::relay_url))
}

fn generate_hex_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn apply_control_status(hub: &ControlHub, current_user_id: &str, device: &mut DeviceRecord) {
    device.control_connected = if device.access_role == ACCESS_ROLE_OWNER {
        hub.is_connected(current_user_id, &device.device_id)
    } else if let Some(owner_username) = device.owner_username.as_deref() {
        hub.is_connected_by_owner_username(owner_username, &device.device_id)
    } else {
        false
    };
}

fn command_type_name(command: &ServerToHostCommand) -> &'static str {
    match command {
        ServerToHostCommand::StartShare { .. } => "start_share",
        ServerToHostCommand::StopShare => "stop_share",
        ServerToHostCommand::RotatePairingCode => "rotate_pairing_code",
        ServerToHostCommand::SetControlMode { .. } => "set_control_mode",
        ServerToHostCommand::SetPrivacyScreen { .. } => "set_privacy_screen",
        ServerToHostCommand::DisconnectPeer { .. } => "disconnect_peer",
        ServerToHostCommand::GetSnapshot => "get_snapshot",
        ServerToHostCommand::SendWol { .. } => "send_wol",
        ServerToHostCommand::RequestApproval { .. } => "request_approval",
        ServerToHostCommand::RequestRelaySession { .. } => "request_relay_session",
        ServerToHostCommand::WebRtcOffer { .. } => "webrtc_offer",
    }
}

fn expected_signaling_addr_for_host(raw: &str) -> Option<SocketAddrV4> {
    let trimmed = raw.trim();
    let base = match trimmed.parse::<SocketAddrV4>() {
        Ok(sa) => sa,
        Err(_) => SocketAddrV4::new(trimmed.parse::<Ipv4Addr>().ok()?, DEFAULT_PORT),
    };
    let signaling_port = base.port().checked_add(1)?;
    Some(SocketAddrV4::new(*base.ip(), signaling_port))
}

fn resolve_allowed_host_addr(
    raw_address: &str,
    explicit_signaling_port: Option<u16>,
) -> std::result::Result<SocketAddrV4, Response<Full<Bytes>>> {
    let trimmed = raw_address.trim();
    let base_addr = match trimmed.parse::<SocketAddrV4>() {
        Ok(addr) => addr,
        Err(_) => match trimmed.parse::<Ipv4Addr>() {
            Ok(ip) => SocketAddrV4::new(ip, DEFAULT_PORT),
            Err(_) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "Host address must be a valid IPv4 address or IPv4:port.",
                ));
            }
        },
    };

    if !is_allowed_ip(*base_addr.ip()) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Target IP address is not a private, shared VPN (100.64.0.0/10), link-local, or loopback IPv4 address.",
        ));
    }

    if base_addr.port() == 0 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Host port must be between 1 and 65535.",
        ));
    }

    let signaling_port = match explicit_signaling_port {
        Some(0) => {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Signaling port must be between 1 and 65535.",
            ));
        }
        Some(port) => port,
        None => base_addr.port().checked_add(1).ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "Host port 65535 cannot derive a port + 1 signaling port.",
            )
        })?,
    };

    Ok(SocketAddrV4::new(*base_addr.ip(), signaling_port))
}

fn parse_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            let decoded = decode_path_segment(v)?;
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn extract_guest_token<'a>(body_token: Option<&'a str>, headers: &'a HeaderMap) -> Option<&'a str> {
    body_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-guest-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn static_response(body: &'static str, content_type: &'static str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn cors_preflight_response() -> Response<Full<Bytes>> {
    let mut resp = empty_response(StatusCode::NO_CONTENT);
    let headers = resp.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PATCH, PUT, DELETE, OPTIONS"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Authorization, X-Guest-Token"),
    );
    resp
}

fn with_cors(mut response: Response<Full<Bytes>>) -> Response<Full<Bytes>> {
    response
        .headers_mut()
        .entry(ACCESS_CONTROL_ALLOW_ORIGIN)
        .or_insert_with(|| HeaderValue::from_static("*"));
    response
}

fn optional_bearer_token(
    headers: &HeaderMap,
) -> std::result::Result<Option<&str>, Response<Full<Bytes>>> {
    let Some(header) = headers.get(AUTHORIZATION) else {
        return Ok(None);
    };
    let Ok(value) = header.to_str() else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Invalid Authorization header.",
        ));
    };
    let Some(token) = value.strip_prefix("Bearer ") else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Authorization header must use the Bearer scheme.",
        ));
    };
    if token.trim().is_empty() {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Bearer token cannot be empty.",
        ));
    }
    Ok(Some(token.trim()))
}

fn bearer_token(headers: &HeaderMap) -> std::result::Result<&str, Response<Full<Bytes>>> {
    match optional_bearer_token(headers)? {
        Some(token) => Ok(token),
        None => Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Missing Authorization Bearer token.",
        )),
    }
}

async fn read_json<T: DeserializeOwned>(
    body: Incoming,
) -> std::result::Result<T, Response<Full<Bytes>>> {
    let bytes = Limited::new(body, MAX_BODY_BYTES)
        .collect()
        .await
        .map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                "Request body is too large or unreadable.",
            )
        })?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| {
        error_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid JSON body: {error}"),
        )
    })
}

async fn read_json_or_default<T: DeserializeOwned + Default>(
    body: Incoming,
) -> std::result::Result<T, Response<Full<Bytes>>> {
    let bytes = Limited::new(body, MAX_BODY_BYTES)
        .collect()
        .await
        .map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                "Request body is too large or unreadable.",
            )
        })?
        .to_bytes();
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        error_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid JSON body: {error}"),
        )
    })
}

fn control_hub_error_response(error: ControlHubError) -> Response<Full<Bytes>> {
    match error {
        ControlHubError::HostOffline => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, error.to_string())
        }
        ControlHubError::Timeout => error_response(StatusCode::GATEWAY_TIMEOUT, error.to_string()),
        ControlHubError::Disconnected => error_response(StatusCode::BAD_GATEWAY, error.to_string()),
        ControlHubError::QueueFull => {
            error_response(StatusCode::TOO_MANY_REQUESTS, error.to_string())
        }
        ControlHubError::Protocol(msg) => error_response(StatusCode::BAD_GATEWAY, msg),
    }
}

fn store_error_response(error: StoreError) -> Response<Full<Bytes>> {
    match error {
        StoreError::BadRequest(msg) => error_response(StatusCode::BAD_REQUEST, msg),
        StoreError::Unauthorized(msg) => error_response(StatusCode::UNAUTHORIZED, msg),
        StoreError::Forbidden(msg) => error_response(StatusCode::FORBIDDEN, msg),
        StoreError::TotpRequired(msg) => json_response(
            StatusCode::UNAUTHORIZED,
            &ApiErrorResponse {
                error: msg,
                totp_required: true,
            },
        ),
        StoreError::Conflict(msg) => error_response(StatusCode::CONFLICT, msg),
        StoreError::NotFound(msg) => error_response(StatusCode::NOT_FOUND, msg),
        StoreError::Internal(_) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.")
        }
    }
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response<Full<Bytes>> {
    match serde_json::to_vec(body) {
        Ok(bytes) => {
            let mut response = Response::new(Full::new(Bytes::from(bytes)));
            *response.status_mut() = status;
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(JSON_CONTENT_TYPE));
            response
        }
        Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(
        status,
        &ApiErrorResponse {
            error: message.into(),
            totp_required: false,
        },
    )
}

fn empty_response(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
}
