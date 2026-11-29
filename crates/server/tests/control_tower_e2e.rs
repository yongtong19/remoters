use std::{net::SocketAddr, time::Duration};

use remoters_core::account::{
    AccountClient, AccountError, AuditLogsResponse, DeviceCommandResponse, DeviceHeartbeat,
    DeviceShareResponse, DeviceSharesResponse, GuestInvitePublicInfo, GuestInviteResponse,
    GuestRedeemResponse, HostApprovalResponse, HostControlSnapshot, HostToServerEvent,
    PERM_CONTROL, PERM_VIEW_ONLY, RegistrationInviteResponse, RelayInfoResponse,
    RelayTicketResponse, ServerControlEnvelope, ServerToHostCommand, SessionsResponse,
    TotpSetupResponse, UpdateDeviceRequest, WebRtcIceServersResponse, WolResponse,
};
use remoters_server::{
    AccountServer, RegistrationMode, ServerConfig,
    control_hub::{
        WsMessage, WsReader, build_wol_magic_packet, compute_websocket_accept, parse_mac_address,
        write_ws_close, write_ws_text,
    },
    store::totp,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::timeout,
};

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.map(|v| serde_json::to_string(v).unwrap());
    let auth = bearer
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = match payload {
        Some(ref p) => format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{p}",
            p.len()
        ),
        None => {
            format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Connection: close\r\n\r\n")
        }
    };
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, resp_body.to_owned())
}

async fn connect_host_ws(
    addr: SocketAddr,
    device_id: &str,
    bearer: &str,
) -> (
    WsReader<tokio::io::ReadHalf<TcpStream>>,
    tokio::io::WriteHalf<TcpStream>,
) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let ws_key = "dGhlIHNhbXBsZSBub25jZQ==";
    let req = format!(
        "GET /api/v1/host/control/ws?device_id={device_id} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {bearer}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: {ws_key}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut head_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !head_buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.unwrap();
        head_buf.push(byte[0]);
    }
    let head = String::from_utf8(head_buf).unwrap();
    assert!(
        head.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols, got:\n{head}"
    );
    let expected_accept = compute_websocket_accept(ws_key);
    assert!(
        head.lines().any(|l| {
            let Some((k, v)) = l.split_once(':') else {
                return false;
            };
            k.eq_ignore_ascii_case("sec-websocket-accept") && v.trim() == expected_accept
        }),
        "missing or invalid Sec-WebSocket-Accept in:\n{head}"
    );

    let (read_half, write_half) = tokio::io::split(stream);
    (WsReader::new(read_half, false), write_half)
}

async fn spawn_mock_webrtc_host(
    expected_code: &'static str,
    expect_view_only: Option<bool>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sig_port = listener.local_addr().unwrap().port();
    assert!(sig_port > 1);
    let quic_port = sig_port - 1;

    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let mut total = Vec::new();
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            total.extend_from_slice(&buf[..n]);
            if let Some(pos) = total.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = std::str::from_utf8(&total[..pos]).unwrap();
                let content_len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if total.len() >= pos + 4 + content_len {
                    break;
                }
            }
        }
        let req_str = String::from_utf8(total).unwrap();
        let (_head, body) = req_str.split_once("\r\n\r\n").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["code"], expected_code);
        if let Some(vo) = expect_view_only {
            assert_eq!(parsed["view_only"], vo);
        }

        // Upstream returns can_control: true so we can verify server clamps it to false for view_only!
        let answer_json = r#"{"sdp":"v=0\r\ns=answer\r\n","format":{"codec":"h264","width":1920,"height":1080,"fps":60,"hdr":false},"can_control":true}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer_json}",
            answer_json.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    (quic_port, handle)
}

#[tokio::test]
async fn host_ws_control_channel_commands_and_audit_log() {
    let server = AccountServer::bind(ServerConfig::in_memory("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    let alice = client
        .register("alice_ctrl", "password-1234", Some("Alice"))
        .await
        .unwrap();
    let bob = client
        .register("bob_ctrl", "password-1234", Some("Bob"))
        .await
        .unwrap();

    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "mac-studio".into(),
                name: "Mac Studio".into(),
                platform: "macOS".into(),
                host_address: Some("127.0.0.1:47821".into()),
                pairing_code: Some("pair-alpha".into()),
                sharing: false,
                view_only: false,
                display_label: "Main".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Offline host returns 503 for remote commands.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/mac-studio/commands",
        Some(&alice.token),
        Some(&serde_json::json!({ "type": "get_snapshot" })),
    )
    .await;
    assert_eq!(status, 503);

    // Non-owner Bob cannot open a WS for Alice's device.
    let (status, _) = http_json(
        addr,
        "GET",
        "/api/v1/host/control/ws?device_id=mac-studio",
        Some(&bob.token),
        None,
    )
    .await;
    assert_eq!(status, 404);

    // Alice's host connects over RFC 6455 WebSocket.
    let (mut ws_reader, mut ws_writer) = connect_host_ws(addr, "mac-studio", &alice.token).await;

    // Wait briefly for server WS task to register the host, then verify control_connected = true.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let devices = client.list_devices(&alice.token).await.unwrap();
    assert_eq!(devices.len(), 1);
    assert!(devices[0].control_connected);

    // Host sends Hello with snapshot.
    let hello = HostToServerEvent::Hello {
        device_id: "mac-studio".into(),
        snapshot: Some(HostControlSnapshot {
            device_id: "mac-studio".into(),
            sharing: true,
            view_only: false,
            privacy_screen: false,
            host_address: Some("127.0.0.1:47821".into()),
            pairing_code: Some("pair-alpha".into()),
            display_label: "Studio Display".into(),
            active_viewers: 0,
            metrics: None,
            ..Default::default()
        }),
    };
    write_ws_text(
        &mut ws_writer,
        &serde_json::to_string(&hello).unwrap(),
        true,
    )
    .await
    .unwrap();

    // Spawn a mock host responder loop handling 2 remote commands.
    let host_loop = tokio::spawn(async move {
        for expected in ["rotate_pairing_code", "set_privacy_screen"] {
            let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WsMessage::Text(raw) = msg else {
                panic!("expected text envelope");
            };
            let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
            let reply = match (&env.command, expected) {
                (ServerToHostCommand::RotatePairingCode, "rotate_pairing_code") => {
                    HostToServerEvent::CommandResult {
                        request_id: env.request_id,
                        ok: true,
                        message: Some("rotated".into()),
                        snapshot: Some(HostControlSnapshot {
                            device_id: "mac-studio".into(),
                            sharing: true,
                            view_only: false,
                            privacy_screen: false,
                            host_address: Some("127.0.0.1:47821".into()),
                            pairing_code: Some("pair-beta".into()),
                            display_label: "Studio Display".into(),
                            active_viewers: 0,
                            metrics: None,
                            ..Default::default()
                        }),
                    }
                }
                (ServerToHostCommand::SetPrivacyScreen { enabled: true }, "set_privacy_screen") => {
                    HostToServerEvent::CommandResult {
                        request_id: env.request_id,
                        ok: true,
                        message: Some("privacy enabled".into()),
                        snapshot: Some(HostControlSnapshot {
                            device_id: "mac-studio".into(),
                            sharing: true,
                            view_only: false,
                            privacy_screen: true,
                            host_address: Some("127.0.0.1:47821".into()),
                            pairing_code: Some("pair-beta".into()),
                            display_label: "Studio Display".into(),
                            active_viewers: 0,
                            metrics: None,
                            ..Default::default()
                        }),
                    }
                }
                other => panic!("unexpected command: {other:?}"),
            };
            write_ws_text(
                &mut ws_writer,
                &serde_json::to_string(&reply).unwrap(),
                true,
            )
            .await
            .unwrap();
        }
        let _ = write_ws_close(&mut ws_writer, 1000, "done", true).await;
    });

    // Send rotate_code (alias) and set_privacy_screen commands.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/mac-studio/commands",
        Some(&alice.token),
        Some(&serde_json::json!({ "type": "rotate_code" })),
    )
    .await;
    assert_eq!(status, 200, "rotate command failed: {body}");
    let resp: DeviceCommandResponse = serde_json::from_str(&body).unwrap();
    assert!(resp.ok);
    assert_eq!(
        resp.snapshot.unwrap().pairing_code.as_deref(),
        Some("pair-beta")
    );

    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/mac-studio/commands",
        Some(&alice.token),
        Some(&serde_json::json!({ "type": "set_privacy_screen", "enabled": true })),
    )
    .await;
    assert_eq!(status, 200, "privacy command failed: {body}");
    let resp: DeviceCommandResponse = serde_json::from_str(&body).unwrap();
    assert!(resp.ok);
    assert!(resp.snapshot.unwrap().privacy_screen);

    // Internal commands & raw SendWol must be rejected on /commands (400).
    for bad_cmd in [
        serde_json::json!({
            "type": "request_approval",
            "request_id": "fake",
            "viewer_label": "attacker",
            "permission": "control"
        }),
        serde_json::json!({
            "type": "request_relay_session",
            "session_id": "fake",
            "relay_addr": "8.8.8.8:1234",
            "host_ticket": "{}",
            "peer_candidates": [],
            "expires_at_unix_ms": 0
        }),
        serde_json::json!({
            "type": "send_wol",
            "mac_address": "AA:BB:CC:DD:EE:FF",
            "broadcast_addr": "8.8.8.8:9"
        }),
    ] {
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/v1/devices/mac-studio/commands",
            Some(&alice.token),
            Some(&bad_cmd),
        )
        .await;
        assert_eq!(
            status, 400,
            "internal/wol command must be rejected on /commands: {bad_cmd}"
        );
    }

    // IDOR: Bob must be rejected when sending a command to Alice's device.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/mac-studio/commands",
        Some(&bob.token),
        Some(&serde_json::json!({ "type": "stop_share" })),
    )
    .await;
    assert!(status == 403 || status == 404);

    host_loop.await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let devices = client.list_devices(&alice.token).await.unwrap();
    assert!(!devices[0].control_connected);

    // Audit log must contain remote_command entries.
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/audit?device_id=mac-studio&limit=20",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let audit: AuditLogsResponse = serde_json::from_str(&body).unwrap();
    assert!(
        audit
            .logs
            .iter()
            .filter(|l| l.event_type == "remote_command")
            .count()
            >= 2
    );

    server.shutdown().await;
}

#[tokio::test]
async fn wol_sends_udp_magic_packet_and_supports_peer_host_delegation() {
    let server = AccountServer::bind(ServerConfig::in_memory("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    let alice = client
        .register("alice_wol", "password-1234", None)
        .await
        .unwrap();
    let bob = client
        .register("bob_wol", "password-1234", None)
        .await
        .unwrap();

    // Register sleeping PC with MAC + always-on Mac mini node.
    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "win-pc".into(),
                name: "Gaming PC".into(),
                platform: "Windows".into(),
                mac_address: Some("aa-bb-cc-dd-ee-ff".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "mac-mini".into(),
                name: "Mac mini LAN Relay".into(),
                platform: "macOS".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 1. Direct UDP Magic Packet captured on loopback UDP listener.
    let udp_sink = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sink_addr = udp_sink.local_addr().unwrap();

    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/win-pc/wol",
        Some(&alice.token),
        Some(&serde_json::json!({ "broadcast_addr": sink_addr.to_string() })),
    )
    .await;
    assert_eq!(status, 200, "direct WOL failed: {body}");
    let wol_resp: WolResponse = serde_json::from_str(&body).unwrap();
    assert!(wol_resp.sent);
    assert_eq!(wol_resp.mac_address, "AA:BB:CC:DD:EE:FF");
    assert_eq!(wol_resp.via, "direct");

    let mut pkt = [0u8; 256];
    let (n, _) = timeout(Duration::from_secs(2), udp_sink.recv_from(&mut pkt))
        .await
        .unwrap()
        .unwrap();
    let expected_pkt = build_wol_magic_packet(parse_mac_address("AA:BB:CC:DD:EE:FF").unwrap());
    assert_eq!(&pkt[..n], &expected_pkt[..]);

    // 2. SSRF rejection on public broadcast_addr.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/win-pc/wol",
        Some(&alice.token),
        Some(&serde_json::json!({ "broadcast_addr": "8.8.8.8:9" })),
    )
    .await;
    assert_eq!(status, 403);

    // 3. Peer delegation over ControlHub WS to always-on mac-mini.
    let (mut ws_reader, mut ws_writer) = connect_host_ws(addr, "mac-mini", &alice.token).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let relay_host = tokio::spawn(async move {
        let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(raw) = msg else {
            panic!("expected text frame");
        };
        let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
        match env.command {
            ServerToHostCommand::SendWol { mac_address, .. } => {
                assert_eq!(mac_address, "AA:BB:CC:DD:EE:FF");
            }
            other => panic!("expected SendWol, got {other:?}"),
        }
        let reply = HostToServerEvent::CommandResult {
            request_id: env.request_id,
            ok: true,
            message: Some("LAN magic packet dispatched".into()),
            snapshot: None,
        };
        write_ws_text(
            &mut ws_writer,
            &serde_json::to_string(&reply).unwrap(),
            true,
        )
        .await
        .unwrap();
        let _ = write_ws_close(&mut ws_writer, 1000, "done", true).await;
    });

    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/win-pc/wol",
        Some(&alice.token),
        Some(&serde_json::json!({ "relay_via_device_id": "mac-mini" })),
    )
    .await;
    assert_eq!(status, 200, "peer WOL failed: {body}");
    let wol_resp: WolResponse = serde_json::from_str(&body).unwrap();
    assert!(wol_resp.sent);
    assert_eq!(wol_resp.via, "peer:mac-mini");
    relay_host.await.unwrap();

    // 4. IDOR: Bob cannot wake Alice's PC.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/win-pc/wol",
        Some(&bob.token),
        Some(&serde_json::json!({})),
    )
    .await;
    assert!(status == 403 || status == 404);

    server.shutdown().await;
}

#[tokio::test]
async fn guest_invite_lifecycle_atomic_max_uses_view_only_enforcement_and_approval() {
    let server = AccountServer::bind(ServerConfig::in_memory("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    let alice = client
        .register("alice_guest", "password-1234", None)
        .await
        .unwrap();

    let (quic_port, mock_host) = spawn_mock_webrtc_host("secret-host-pair", Some(true)).await;

    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "demo-box".into(),
                name: "Demo Mac".into(),
                platform: "macOS".into(),
                host_address: Some(format!("127.0.0.1:{quic_port}")),
                pairing_code: Some("secret-host-pair".into()),
                sharing: true,
                view_only: false,
                display_label: "Built-in".into(),
                require_approval: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Create a view_only guest invite with max_uses = 1.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/demo-box/guest-invites",
        Some(&alice.token),
        Some(&serde_json::json!({
            "label": "Support Session",
            "permission": PERM_VIEW_ONLY,
            "max_uses": 1,
            "expires_in_secs": 3600
        })),
    )
    .await;
    assert_eq!(status, 201, "create guest invite failed: {body}");
    let created: GuestInviteResponse = serde_json::from_str(&body).unwrap();
    let code = created.invite.code.clone();

    // Public metadata endpoint exposes safe metadata only (never pairing code).
    let (status, body) = http_json(addr, "GET", &format!("/api/v1/guest/{code}"), None, None).await;
    assert_eq!(status, 200);
    assert!(!body.contains("secret-host-pair"));
    let info: GuestInvitePublicInfo = serde_json::from_str(&body).unwrap();
    assert_eq!(info.device_name, "Demo Mac");
    assert_eq!(info.permission, PERM_VIEW_ONLY);
    assert_eq!(info.uses_remaining, Some(1));
    assert!(info.require_approval);

    // Concurrent redeem race against max_uses = 1: exactly ONE succeeds.
    let path = format!("/api/v1/guest/{code}/redeem");
    let (r1, r2, r3) = tokio::join!(
        http_json(addr, "POST", &path, None, None),
        http_json(addr, "POST", &path, None, None),
        http_json(addr, "POST", &path, None, None),
    );
    let results = [r1, r2, r3];
    let ok_responses: Vec<_> = results.iter().filter(|(s, _)| *s == 200).collect();
    assert_eq!(
        ok_responses.len(),
        1,
        "expected exactly 1 atomic redeem to win max_uses=1, got {results:?}"
    );
    let redeemed: GuestRedeemResponse = serde_json::from_str(&ok_responses[0].1).unwrap();
    assert!(redeemed.view_only);
    assert!(redeemed.pairing_code.is_none());

    // Direct WebRTC offer while require_approval=true and host offline must be rejected with 403.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        None,
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "demo-box",
            "guest_token": redeemed.guest_token,
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    assert_eq!(status, 403);

    // Relay ticket request while require_approval=true (on a relay-enabled server) is tested below;
    // here verify unapproved guest cannot bypass require_approval via /webrtc/offer.

    // Connect host WS and handle approval flow (deny first, approve second).
    let (mut ws_reader, mut ws_writer) = connect_host_ws(addr, "demo-box", &alice.token).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let approval_host = tokio::spawn(async move {
        for (approve, reason) in [(false, "Not right now"), (true, "Welcome")] {
            let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let WsMessage::Text(raw) = msg else {
                panic!("expected text");
            };
            let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
            assert!(matches!(
                env.command,
                ServerToHostCommand::RequestApproval { .. }
            ));
            let dec = HostToServerEvent::ApprovalDecision {
                request_id: env.request_id,
                approved: approve,
                reason: Some(reason.into()),
            };
            write_ws_text(&mut ws_writer, &serde_json::to_string(&dec).unwrap(), true)
                .await
                .unwrap();
        }
        let _ = write_ws_close(&mut ws_writer, 1000, "done", true).await;
    });

    // First approval request -> denied.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/demo-box/approval",
        None,
        Some(&serde_json::json!({
            "guest_token": redeemed.guest_token,
            "viewer_label": "Support Engineer"
        })),
    )
    .await;
    assert_eq!(status, 200);
    let app_resp: HostApprovalResponse = serde_json::from_str(&body).unwrap();
    assert!(!app_resp.approved);

    // Second approval request -> approved (caches approval grant for WebRTC offer!).
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/demo-box/approval",
        None,
        Some(&serde_json::json!({
            "guest_token": redeemed.guest_token,
            "viewer_label": "Support Engineer"
        })),
    )
    .await;
    assert_eq!(status, 200);
    let app_resp: HostApprovalResponse = serde_json::from_str(&body).unwrap();
    assert!(app_resp.approved);
    approval_host.await.unwrap();

    // Guest attempting to pivot to a wrong signaling port on localhost must be rejected with 403!
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        None,
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "signaling_port": 12345,
            "device_id": "demo-box",
            "guest_token": redeemed.guest_token,
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    assert_eq!(status, 403);

    // Approved guest connects via WebRTC proxy without raw pairing code -> server injects code and enforces view_only!
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        None,
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "demo-box",
            "guest_token": redeemed.guest_token,
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    mock_host.await.unwrap();
    assert_eq!(status, 200, "guest WebRTC offer failed: {body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        answer["can_control"], false,
        "view_only guest must have can_control clamped to false"
    );

    // Revoking guest invite invalidates the redeemed guest_token immediately.
    let (status, _) = http_json(
        addr,
        "DELETE",
        &format!(
            "/api/v1/devices/demo-box/guest-invites/{}",
            created.invite.id
        ),
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 204);

    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        None,
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "demo-box",
            "guest_token": redeemed.guest_token,
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    assert_eq!(status, 401);

    // Verify guest_redeem and session_connect are logged in audit_logs.
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/audit?device_id=demo-box&limit=50",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let audit: AuditLogsResponse = serde_json::from_str(&body).unwrap();
    assert!(audit.logs.iter().any(|l| l.event_type == "guest_redeem"));
    assert!(audit.logs.iter().any(|l| l.event_type == "session_connect"));
    assert!(audit.logs.iter().any(|l| l.event_type == "host_approval"));

    server.shutdown().await;
}

#[tokio::test]
async fn device_update_sharing_and_idor_rejection() {
    let server = AccountServer::bind(ServerConfig::in_memory("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    let alice = client
        .register("alice_share", "password-1234", None)
        .await
        .unwrap();
    let bob = client
        .register("bob_share", "password-1234", None)
        .await
        .unwrap();
    let eve = client
        .register("eve_idor", "password-1234", None)
        .await
        .unwrap();

    let (quic_port, mock_host) = spawn_mock_webrtc_host("alice-code", Some(true)).await;

    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "office-pc".into(),
                name: "Office PC".into(),
                platform: "Windows".into(),
                host_address: Some(format!("127.0.0.1:{quic_port}")),
                pairing_code: Some("alice-code".into()),
                sharing: true,
                view_only: false,
                display_label: "4K".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Alice updates device metadata via PATCH.
    let (status, body) = http_json(
        addr,
        "PATCH",
        "/api/v1/devices/office-pc",
        Some(&alice.token),
        Some(
            &serde_json::to_value(UpdateDeviceRequest {
                name: Some("Office Workstation".into()),
                group_name: Some("Engineering".into()),
                tags: Some(vec!["gpu".into(), "4k".into()]),
                mac_address: Some("11:22:33:44:55:66".into()),
                require_approval: Some(false),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, 200, "PATCH failed: {body}");
    assert!(body.contains("Office Workstation"));
    assert!(body.contains("Engineering"));

    // Alice shares device with Bob as view_only.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/office-pc/shares",
        Some(&alice.token),
        Some(&serde_json::json!({
            "username": "bob_share",
            "permission": PERM_VIEW_ONLY,
            "allow_file_transfer": false,
            "require_approval": false
        })),
    )
    .await;
    assert_eq!(status, 201, "share create failed: {body}");
    let share_resp: DeviceShareResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(share_resp.share.grantee_username, "bob_share");

    // List shares as owner.
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/devices/office-pc/shares",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let shares: DeviceSharesResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(shares.shares.len(), 1);

    // Bob sees shared device with view_only=true and stripped pairing_code.
    let bob_devices = client.list_devices(&bob.token).await.unwrap();
    assert_eq!(bob_devices.len(), 1);
    assert_eq!(bob_devices[0].access_role, "shared");
    assert_eq!(
        bob_devices[0].owner_username.as_deref(),
        Some("alice_share")
    );
    assert!(bob_devices[0].view_only);
    assert!(bob_devices[0].pairing_code.is_none());

    // IDOR: Bob (even as grantee!) cannot PATCH, DELETE, create guest invites, or list shares.
    let (s_patch, _) = http_json(
        addr,
        "PATCH",
        "/api/v1/devices/office-pc",
        Some(&bob.token),
        Some(&serde_json::json!({ "name": "Hacked" })),
    )
    .await;
    assert!(s_patch == 403 || s_patch == 404);
    let (s_inv, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/office-pc/guest-invites",
        Some(&bob.token),
        Some(&serde_json::json!({ "permission": PERM_CONTROL })),
    )
    .await;
    assert!(s_inv == 403 || s_inv == 404);

    // IDOR: Unrelated Eve cannot proxy WebRTC to Alice's device.
    let (s_eve, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&eve.token),
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "office-pc",
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    assert_eq!(s_eve, 403);

    // Bob (view_only grantee) CAN connect via WebRTC proxy, and can_control is clamped to false.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&bob.token),
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "office-pc",
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    mock_host.await.unwrap();
    assert_eq!(status, 200, "shared WebRTC connect failed: {body}");
    let ans: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(ans["can_control"], false);

    // Alice revokes Bob's share -> Bob loses access immediately.
    let (status, _) = http_json(
        addr,
        "DELETE",
        &format!("/api/v1/devices/office-pc/shares/{}", bob.user.id),
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 204);
    assert!(client.list_devices(&bob.token).await.unwrap().is_empty());

    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&bob.token),
        Some(&serde_json::json!({
            "address": format!("127.0.0.1:{quic_port}"),
            "device_id": "office-pc",
            "sdp": "v=0\r\n"
        })),
    )
    .await;
    assert_eq!(status, 403);

    server.shutdown().await;
}

#[tokio::test]
async fn totp_2fa_sessions_password_change_and_registration_modes() {
    // 1. Test RegistrationMode::Invite with admin invites + 2FA + sessions + password change.
    let mut cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    cfg.registration_mode = RegistrationMode::Invite;
    let server = AccountServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    // In Invite mode, uninvited registration is strictly blocked with 403.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(&serde_json::json!({
            "username": "member_no_invite",
            "password": "member-password-123"
        })),
    )
    .await;
    assert_eq!(status, 403);

    // Bootstrap admin account (as exists when an operator switches a server to Invite mode).
    let admin = server
        .store()
        .register("admin_user", "admin-password-123", None)
        .await
        .unwrap();
    assert!(admin.user.is_admin());

    // Uninvited HTTP registration still returns 403 even after admin exists.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(&serde_json::json!({
            "username": "member_no_invite_2",
            "password": "member-password-123"
        })),
    )
    .await;
    assert_eq!(status, 403);

    // Admin creates a single-use registration invite.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/admin/invites",
        Some(&admin.token),
        Some(&serde_json::json!({ "max_uses": 1, "expires_in_secs": 3600 })),
    )
    .await;
    assert_eq!(status, 201, "admin create invite failed: {body}");
    let inv: RegistrationInviteResponse = serde_json::from_str(&body).unwrap();

    // Member registers with invite code.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(&serde_json::json!({
            "username": "invited_member",
            "password": "member-password-123",
            "invite_code": inv.invite.code,
            "device_label": "Test Browser"
        })),
    )
    .await;
    assert_eq!(status, 201, "invited register failed: {body}");
    let member: remoters_core::account::AuthSession = serde_json::from_str(&body).unwrap();
    assert!(!member.user.is_admin());

    // Non-admin member cannot list/create admin invites -> 403.
    let (status, _) = http_json(
        addr,
        "GET",
        "/api/v1/admin/invites",
        Some(&member.token),
        None,
    )
    .await;
    assert_eq!(status, 403);

    // Reusing exhausted single-use invite fails.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(&serde_json::json!({
            "username": "third_user",
            "password": "member-password-123",
            "invite_code": inv.invite.code
        })),
    )
    .await;
    assert!(status == 400 || status == 403 || status == 409);

    // 2FA TOTP Setup & Enable for member.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/2fa/setup",
        Some(&member.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let setup: TotpSetupResponse = serde_json::from_str(&body).unwrap();
    assert!(setup.otpauth_uri.starts_with("otpauth://totp/"));
    assert!(
        setup
            .qr_code_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/png;base64,")),
        "expected PNG QR data URL from totp-rs"
    );

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let valid_code = totp::code_at(&setup.secret, now_secs).unwrap();

    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/2fa/enable",
        Some(&member.token),
        Some(&serde_json::json!({ "code": valid_code })),
    )
    .await;
    assert_eq!(status, 204, "enable 2FA failed: {body}");

    // Login without TOTP code returns 401 with totp_required: true.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(&serde_json::json!({
            "username": "invited_member",
            "password": "member-password-123"
        })),
    )
    .await;
    assert_eq!(status, 401);
    let err_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(err_json["totp_required"], true);

    // Also verify AccountClient surfaces AccountError::TotpRequired!
    let client_err = client
        .login("invited_member", "member-password-123")
        .await
        .unwrap_err();
    assert!(
        client_err
            .downcast_ref::<AccountError>()
            .unwrap()
            .is_totp_required()
    );

    // Login with wrong TOTP code returns 401.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(&serde_json::json!({
            "username": "invited_member",
            "password": "member-password-123",
            "totp_code": "000000"
        })),
    )
    .await;
    assert_eq!(status, 401);

    // Login with valid TOTP code succeeds and creates a 2nd session.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(&serde_json::json!({
            "username": "invited_member",
            "password": "member-password-123",
            "totp_code": valid_code,
            "device_label": "Desktop Client"
        })),
    )
    .await;
    assert_eq!(status, 200, "2FA login failed: {body}");
    let session2: remoters_core::account::AuthSession = serde_json::from_str(&body).unwrap();
    assert!(session2.user.totp_enabled);

    // List sessions: must NEVER expose raw bearer tokens!
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/auth/sessions",
        Some(&session2.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert!(!body.contains(&member.token));
    assert!(!body.contains(&session2.token));
    let sessions: SessionsResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(sessions.sessions.len(), 2);
    let other_session = sessions.sessions.iter().find(|s| !s.current).unwrap();

    // Revoke the first session and confirm its token immediately fails with 401.
    let (status, _) = http_json(
        addr,
        "DELETE",
        &format!("/api/v1/auth/sessions/{}", other_session.session_id),
        Some(&session2.token),
        None,
    )
    .await;
    assert_eq!(status, 204);
    assert!(client.me(&member.token).await.is_err());
    assert!(client.me(&session2.token).await.is_ok());

    // Change password succeeds and allows login with new password.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/password",
        Some(&session2.token),
        Some(&serde_json::json!({
            "current_password": "member-password-123",
            "new_password": "brand-new-password-999"
        })),
    )
    .await;
    assert_eq!(status, 204, "password change failed: {body}");

    // Disable 2FA requires password or valid TOTP; blank request fails.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/auth/2fa/disable",
        Some(&session2.token),
        Some(&serde_json::json!({})),
    )
    .await;
    assert!(status == 400 || status == 401);

    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/auth/2fa/disable",
        Some(&session2.token),
        Some(&serde_json::json!({ "password": "brand-new-password-999" })),
    )
    .await;
    assert_eq!(status, 204, "disable 2FA failed: {body}");

    // Now login works with new password and no TOTP code!
    let fresh = client
        .login("invited_member", "brand-new-password-999")
        .await
        .unwrap();
    assert!(!fresh.user.totp_enabled);

    server.shutdown().await;

    // 2. Test RegistrationMode::Closed blocks registration.
    let mut closed_cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    closed_cfg.registration_mode = RegistrationMode::Closed;
    let closed_server = AccountServer::bind(closed_cfg).await.unwrap();
    let (status, _) = http_json(
        closed_server.local_addr(),
        "POST",
        "/api/v1/auth/register",
        None,
        Some(&serde_json::json!({
            "username": "blocked_user",
            "password": "password-1234"
        })),
    )
    .await;
    assert_eq!(status, 403);
    closed_server.shutdown().await;
}

#[tokio::test]
async fn relay_info_and_ticket_issuance_notifies_online_host() {
    let mut cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    cfg.relay_bind = Some("127.0.0.1:0".parse().unwrap());
    cfg.public_host = Some("relay.example.test".into());
    let server = AccountServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let relay_port = server.relay_addr().unwrap().port();
    let expected_relay_url = format!("http://relay.example.test:{relay_port}");
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    // /health and /api/v1/relay/info advertise embedded iroh-relay availability.
    let health = client.health().await.unwrap();
    assert!(health.relay_enabled);

    let (status, body) = http_json(addr, "GET", "/api/v1/relay/info", None, None).await;
    assert_eq!(status, 200);
    let info: RelayInfoResponse = serde_json::from_str(&body).unwrap();
    assert!(info.enabled);
    assert_eq!(info.mode, "iroh");
    assert_eq!(
        info.iroh_relay_url.as_deref(),
        Some(expected_relay_url.as_str())
    );
    assert_eq!(
        info.relay_addr.as_deref(),
        Some(expected_relay_url.as_str())
    );

    let alice = client
        .register("alice_relay", "password-1234", None)
        .await
        .unwrap();
    let eve = client
        .register("eve_relay", "password-1234", None)
        .await
        .unwrap();

    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "nat-host".into(),
                name: "NAT Host".into(),
                platform: "Linux".into(),
                host_address: Some("100.64.1.2:47821".into()),
                pairing_code: Some("owner-pair-secret".into()),
                sharing: true,
                iroh_endpoint_id: Some("iroh-endpoint-test-id-001".into()),
                iroh_direct_addrs: Some(vec!["198.51.100.20:47821".into()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Connect host WS to receive RequestRelaySession notification.
    let (mut ws_reader, mut ws_writer) = connect_host_ws(addr, "nat-host", &alice.token).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Unauthorized Eve cannot request a relay ticket for Alice's device.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/nat-host/relay-ticket",
        Some(&eve.token),
        Some(&serde_json::json!({ "viewer_candidates": ["198.51.100.9:50000"] })),
    )
    .await;
    assert_eq!(status, 403);

    // Shared user with require_approval=true must be denied relay ticket if host denies approval.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/nat-host/shares",
        Some(&alice.token),
        Some(&serde_json::json!({
            "username": "eve_relay",
            "permission": PERM_VIEW_ONLY,
            "allow_file_transfer": false,
            "require_approval": true
        })),
    )
    .await;
    assert_eq!(status, 201);

    let deny_addr = addr;
    let eve_token_for_deny = eve.token.clone();
    let deny_req_task = tokio::spawn(async move {
        http_json(
            deny_addr,
            "POST",
            "/api/v1/devices/nat-host/relay-ticket",
            Some(&eve_token_for_deny),
            Some(&serde_json::json!({ "viewer_candidates": ["198.51.100.9:50000"] })),
        )
        .await
    });

    // Host receives RequestApproval over WS and denies it -> relay-ticket returns 403!
    let approval_msg = timeout(Duration::from_secs(2), ws_reader.read_message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(raw_app) = approval_msg else {
        panic!("expected approval request text frame");
    };
    let app_env: ServerControlEnvelope = serde_json::from_str(&raw_app).unwrap();
    assert!(matches!(
        app_env.command,
        ServerToHostCommand::RequestApproval { .. }
    ));
    let deny_evt = HostToServerEvent::ApprovalDecision {
        request_id: app_env.request_id,
        approved: false,
        reason: Some("Denied by host".into()),
    };
    write_ws_text(
        &mut ws_writer,
        &serde_json::to_string(&deny_evt).unwrap(),
        true,
    )
    .await
    .unwrap();
    let (deny_status, _) = deny_req_task.await.unwrap();
    assert_eq!(
        deny_status, 403,
        "unapproved shared user must be blocked from relay-ticket"
    );

    // When host approves view_only shared user, relay-ticket succeeds with view_only=true and pairing_code stripped!
    let approve_addr = addr;
    let eve_token_for_ok = eve.token.clone();
    let approve_req_task = tokio::spawn(async move {
        http_json(
            approve_addr,
            "POST",
            "/api/v1/devices/nat-host/relay-ticket",
            Some(&eve_token_for_ok),
            Some(&serde_json::json!({ "viewer_candidates": ["198.51.100.9:50000"] })),
        )
        .await
    });
    let approval_msg_2 = timeout(Duration::from_secs(2), ws_reader.read_message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(raw_app_2) = approval_msg_2 else {
        panic!("expected approval request text frame");
    };
    let app_env_2: ServerControlEnvelope = serde_json::from_str(&raw_app_2).unwrap();
    let ok_evt = HostToServerEvent::ApprovalDecision {
        request_id: app_env_2.request_id,
        approved: true,
        reason: Some("Welcome".into()),
    };
    write_ws_text(
        &mut ws_writer,
        &serde_json::to_string(&ok_evt).unwrap(),
        true,
    )
    .await
    .unwrap();
    let (ok_status, ok_body) = approve_req_task.await.unwrap();
    assert_eq!(
        ok_status, 200,
        "approved shared relay ticket failed: {ok_body}"
    );
    let eve_ticket: RelayTicketResponse = serde_json::from_str(&ok_body).unwrap();
    assert!(eve_ticket.view_only);
    assert!(
        eve_ticket.pairing_code.is_none(),
        "view_only shared user must not receive raw owner pairing_code"
    );
    assert_eq!(
        eve_ticket.iroh_endpoint_id.as_deref(),
        Some("iroh-endpoint-test-id-001")
    );
    assert_eq!(
        eve_ticket.iroh_relay_url.as_deref(),
        Some(expected_relay_url.as_str())
    );
    // Drain RequestRelaySession notification from Eve's ticket.
    let _ = timeout(Duration::from_secs(2), ws_reader.read_message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // Owner requests a relay ticket -> gets authorized iroh endpoint + relay URL + direct_addrs + pairing_code AND host is notified over WS!
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/nat-host/relay-ticket",
        Some(&alice.token),
        Some(&serde_json::json!({ "viewer_candidates": ["198.51.100.9:50000"] })),
    )
    .await;
    assert_eq!(status, 200, "relay ticket failed: {body}");
    let ticket_resp: RelayTicketResponse = serde_json::from_str(&body).unwrap();
    assert!(ticket_resp.host_notified);
    assert_eq!(ticket_resp.device_id, "nat-host");
    assert_eq!(
        ticket_resp.iroh_endpoint_id.as_deref(),
        Some("iroh-endpoint-test-id-001")
    );
    assert_eq!(
        ticket_resp.iroh_relay_url.as_deref(),
        Some(expected_relay_url.as_str())
    );
    assert_eq!(ticket_resp.direct_addrs, vec!["198.51.100.20:47821"]);
    assert_eq!(ticket_resp.host_candidates, vec!["100.64.1.2:47821"]);
    assert_eq!(
        ticket_resp.pairing_code.as_deref(),
        Some("owner-pair-secret")
    );
    assert!(!ticket_resp.view_only);

    let msg = timeout(Duration::from_secs(2), ws_reader.read_message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let WsMessage::Text(raw) = msg else {
        panic!("expected text frame");
    };
    let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
    match env.command {
        ServerToHostCommand::RequestRelaySession {
            session_id,
            relay_addr,
            peer_candidates,
            ..
        } => {
            assert_eq!(session_id, ticket_resp.session_id);
            assert_eq!(relay_addr, expected_relay_url);
            assert_eq!(peer_candidates, vec!["198.51.100.9:50000"]);
        }
        other => panic!("expected RequestRelaySession, got {other:?}"),
    }

    // Device custom audit event endpoint works for authorized users.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/nat-host/audit",
        Some(&alice.token),
        Some(&serde_json::json!({
            "event_type": "session_disconnect",
            "protocol": "iroh",
            "duration_ms": 42000,
            "details": { "bytes": 1024 }
        })),
    )
    .await;
    assert_eq!(status, 201, "record device audit failed: {body}");

    server.shutdown().await;

    // Also verify external `--iroh-relay-url` mode without embedded `relay_bind`.
    let mut ext_cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    ext_cfg.iroh_relay_url = Some("https://iroh.example.invalid".into());
    let ext_server = AccountServer::bind(ext_cfg).await.unwrap();
    let (status, body) = http_json(
        ext_server.local_addr(),
        "GET",
        "/api/v1/relay/info",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200);
    let ext_info: RelayInfoResponse = serde_json::from_str(&body).unwrap();
    assert!(ext_info.enabled);
    assert_eq!(ext_info.mode, "iroh");
    assert_eq!(
        ext_info.iroh_relay_url.as_deref(),
        Some("https://iroh.example.invalid")
    );
    ext_server.shutdown().await;
}

#[tokio::test]
async fn webrtc_ws_relayed_signaling_and_ice_servers_end_to_end() {
    let mut cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    cfg.ice_stun_urls = vec!["stun:stun.cloudflare.com:3478".into()];
    cfg.ice_turn_url = Some("turn:turn.example.invalid:3478".into());
    cfg.ice_turn_username = Some("turn-user".into());
    cfg.ice_turn_credential = Some("turn-pass".into());

    let server = AccountServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    // Unauthenticated /api/v1/webrtc/ice-servers must be rejected with 401.
    let (status, _) = http_json(addr, "GET", "/api/v1/webrtc/ice-servers", None, None).await;
    assert_eq!(status, 401);

    // Register owner and heartbeat a cloud/NATted host with NO reachable host_address!
    let alice = client
        .register("ws_alice", "password-1234", None)
        .await
        .unwrap();
    client
        .heartbeat(
            &alice.token,
            &DeviceHeartbeat {
                device_id: "cloud-host".into(),
                name: "Cloud-Host".into(),
                platform: "macOS".into(),
                host_address: None,
                pairing_code: Some("ws-host-pair-code".into()),
                sharing: true,
                view_only: false,
                display_label: "Studio Display".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Authenticated Bearer GET /api/v1/webrtc/ice-servers returns STUN + configured static TURN.
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/webrtc/ice-servers",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200, "ice-servers failed: {body}");
    let ice_resp: WebRtcIceServersResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(ice_resp.ice_servers.len(), 2);
    assert_eq!(
        ice_resp.ice_servers[0].urls,
        vec!["stun:stun.cloudflare.com:3478"]
    );
    assert_eq!(
        ice_resp.ice_servers[1].urls,
        vec!["turn:turn.example.invalid:3478"]
    );
    assert_eq!(
        ice_resp.ice_servers[1].username.as_deref(),
        Some("turn-user")
    );
    assert_eq!(
        ice_resp.ice_servers[1].credential.as_deref(),
        Some("turn-pass")
    );

    // Create & redeem a view_only guest invite for cloud-host.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/devices/cloud-host/guest-invites",
        Some(&alice.token),
        Some(&serde_json::json!({
            "label": "Remote Helper",
            "permission": PERM_VIEW_ONLY,
            "max_uses": 1,
            "expires_in_secs": 3600
        })),
    )
    .await;
    assert_eq!(status, 201, "create guest invite failed: {body}");
    let created: GuestInviteResponse = serde_json::from_str(&body).unwrap();

    let (status, body) = http_json(
        addr,
        "POST",
        &format!("/api/v1/guest/{}/redeem", created.invite.code),
        None,
        Some(&serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 200, "redeem guest failed: {body}");
    let redeemed: GuestRedeemResponse = serde_json::from_str(&body).unwrap();
    assert!(redeemed.view_only);
    assert!(redeemed.host_address.is_none());

    // Guest token works on GET /api/v1/webrtc/ice-servers via ?guest_token= query parameter.
    let (status, body) = http_json(
        addr,
        "GET",
        &format!(
            "/api/v1/webrtc/ice-servers?guest_token={}",
            redeemed.guest_token
        ),
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "guest query ice-servers failed: {body}");
    let guest_ice: WebRtcIceServersResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(guest_ice.ice_servers.len(), 2);

    // Guest token also works via X-Guest-Token header.
    {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /api/v1/webrtc/ice-servers HTTP/1.1\r\nHost: {addr}\r\nX-Guest-Token: {}\r\nConnection: close\r\n\r\n",
            redeemed.guest_token
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(
            text.starts_with("HTTP/1.1 200"),
            "expected 200 with X-Guest-Token, got: {text}"
        );
    }

    // While host WS is offline and host_address is None, /api/v1/webrtc/offer returns 503.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&alice.token),
        Some(&serde_json::json!({
            "device_id": "cloud-host",
            "sdp": "v=0\r\ns=offline\r\n"
        })),
    )
    .await;
    assert_eq!(status, 503);

    // Direct /commands must reject server-internal `webrtc_offer`.
    let (status, _) = http_json(
        addr,
        "POST",
        "/api/v1/devices/cloud-host/commands",
        Some(&alice.token),
        Some(&serde_json::json!({
            "type": "webrtc_offer",
            "offer_sdp": "v=0\r\n",
            "pairing_code": "abc"
        })),
    )
    .await;
    assert_eq!(status, 400);

    // Connect Host ControlHub WebSocket for `cloud-host`.
    let (mut ws_reader, mut ws_writer) = connect_host_ws(addr, "cloud-host", &alice.token).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Spawn mock WS host that handles 3 WebRtcOffer commands:
    // 1. Owner full-control offer -> returns 200 answer with can_control: true
    // 2. Guest view_only offer -> asserts view_only=true, replies can_control: true (server MUST clamp to false!)
    // 3. Conflict error offer -> replies ok=false, status_code=409
    let ws_host = tokio::spawn(async move {
        // Offer 1: Owner
        let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(raw) = msg else {
            panic!("expected text frame");
        };
        let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
        match env.command {
            ServerToHostCommand::WebRtcOffer {
                offer_sdp,
                pairing_code,
                width,
                height,
                max_fps,
                codec,
                bitrate_mbps,
                view_only,
                ice_servers,
            } => {
                assert_eq!(offer_sdp, "v=0\r\ns=owner-offer\r\n");
                assert_eq!(pairing_code, "ws-host-pair-code");
                assert_eq!(width, Some(1920));
                assert_eq!(height, Some(1080));
                assert_eq!(max_fps, Some(60));
                assert_eq!(codec.as_deref(), Some("h264"));
                assert_eq!(bitrate_mbps, Some(20));
                assert!(!view_only);
                assert_eq!(ice_servers.len(), 2);
            }
            other => panic!("expected WebRtcOffer, got {other:?}"),
        }
        let ans1 = HostToServerEvent::WebRtcAnswer {
            request_id: env.request_id,
            ok: true,
            answer_sdp: Some("v=0\r\ns=owner-answer\r\n".into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60),
            codec: Some("h264".into()),
            hdr: Some(false),
            can_control: Some(true),
            status_code: Some(200),
            error: None,
        };
        write_ws_text(&mut ws_writer, &serde_json::to_string(&ans1).unwrap(), true)
            .await
            .unwrap();

        // Offer 2: View-only guest
        let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(raw) = msg else {
            panic!("expected text frame");
        };
        let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
        match env.command {
            ServerToHostCommand::WebRtcOffer {
                offer_sdp,
                pairing_code,
                view_only,
                ice_servers,
                ..
            } => {
                assert_eq!(offer_sdp, "v=0\r\ns=guest-offer\r\n");
                assert_eq!(pairing_code, "ws-host-pair-code");
                assert!(view_only, "server must enforce view_only=true for guest");
                assert_eq!(ice_servers.len(), 2);
            }
            other => panic!("expected WebRtcOffer, got {other:?}"),
        }
        // Intentionally set can_control=Some(true) to verify server clamps it to false!
        let ans2 = HostToServerEvent::WebRtcAnswer {
            request_id: env.request_id,
            ok: true,
            answer_sdp: Some("v=0\r\ns=guest-answer\r\n".into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60),
            codec: Some("h264".into()),
            hdr: Some(false),
            can_control: Some(true),
            status_code: Some(200),
            error: None,
        };
        write_ws_text(&mut ws_writer, &serde_json::to_string(&ans2).unwrap(), true)
            .await
            .unwrap();

        // Offer 3: Host rejects with 409 Conflict
        let msg = timeout(Duration::from_secs(3), ws_reader.read_message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let WsMessage::Text(raw) = msg else {
            panic!("expected text frame");
        };
        let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();
        let ans3 = HostToServerEvent::WebRtcAnswer {
            request_id: env.request_id,
            ok: false,
            answer_sdp: None,
            width: None,
            height: None,
            fps: None,
            codec: None,
            hdr: None,
            can_control: None,
            status_code: Some(409),
            error: Some("Active broadcast uses HDR.".into()),
        };
        write_ws_text(&mut ws_writer, &serde_json::to_string(&ans3).unwrap(), true)
            .await
            .unwrap();

        let _ = write_ws_close(&mut ws_writer, 1000, "done", true).await;
    });

    // 1. Owner connects with ONLY device_id (no address, no pairing code — server injects code!).
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&alice.token),
        Some(&serde_json::json!({
            "device_id": "cloud-host",
            "sdp": "v=0\r\ns=owner-offer\r\n",
            "width": 1920,
            "height": 1080,
            "max_fps": 60,
            "codec": "h264",
            "bitrate_mbps": 20
        })),
    )
    .await;
    assert_eq!(status, 200, "owner WS WebRTC offer failed: {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["sdp"], "v=0\r\ns=owner-answer\r\n");
    assert_eq!(parsed["format"]["codec"], "h264");
    assert_eq!(parsed["format"]["width"], 1920);
    assert_eq!(parsed["format"]["height"], 1080);
    assert_eq!(parsed["format"]["fps"], 60);
    assert_eq!(parsed["can_control"], true);

    // 2. Guest connects with guest_token + device_id (no address, no pairing code).
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        None,
        Some(&serde_json::json!({
            "device_id": "cloud-host",
            "guest_token": redeemed.guest_token,
            "sdp": "v=0\r\ns=guest-offer\r\n"
        })),
    )
    .await;
    assert_eq!(status, 200, "guest WS WebRTC offer failed: {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["sdp"], "v=0\r\ns=guest-answer\r\n");
    assert_eq!(
        parsed["can_control"], false,
        "server must clamp can_control=false for view_only guest"
    );

    // 3. Host 409 error propagates cleanly.
    let (status, body) = http_json(
        addr,
        "POST",
        "/api/v1/webrtc/offer",
        Some(&alice.token),
        Some(&serde_json::json!({
            "device_id": "cloud-host",
            "sdp": "v=0\r\ns=conflict\r\n"
        })),
    )
    .await;
    assert_eq!(status, 409, "expected 409 conflict, got {status}: {body}");
    assert!(body.contains("Active broadcast uses HDR."));

    ws_host.await.unwrap();

    // Verify audit log recorded ws_relay webrtc session_connect events.
    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/audit?device_id=cloud-host",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let audit: AuditLogsResponse = serde_json::from_str(&body).unwrap();
    let ws_connects: Vec<_> = audit
        .logs
        .iter()
        .filter(|l| {
            l.event_type == "session_connect"
                && l.protocol.as_deref() == Some("webrtc")
                && l.details
                    .as_ref()
                    .and_then(|d| d.get("signaling"))
                    .and_then(|v| v.as_str())
                    == Some("ws_relay")
        })
        .collect();
    assert!(
        ws_connects.len() >= 2,
        "expected >=2 ws_relay audit logs, got {:?}",
        audit.logs
    );

    server.shutdown().await;
}

#[tokio::test]
async fn coturn_hmac_ice_servers_end_to_end() {
    let mut cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
    cfg.ice_stun_urls = vec!["stun:turn.cn.example.invalid:3478".into()];
    cfg.ice_turn_url = Some(
        "turn:turn.cn.example.invalid:3478?transport=udp,turns:turn.cn.example.invalid:5349?transport=tcp"
            .into(),
    );
    cfg.ice_turn_secret = Some("e2e-coturn-shared-secret".into());
    cfg.ice_turn_ttl_secs = 3600;
    // Also configure static & CF TURN to verify HMAC TURN takes priority 1.
    cfg.ice_turn_username = Some("static-ignored".into());
    cfg.ice_turn_credential = Some("static-ignored".into());
    cfg.cf_turn_token_id = Some("cf-ignored".into());
    cfg.cf_turn_api_token = Some("cf-ignored".into());

    let server = AccountServer::bind(cfg).await.unwrap();
    let addr = server.local_addr();
    let client = AccountClient::new(format!("http://{addr}")).unwrap();

    let alice = client
        .register("hmac_alice", "password-1234", None)
        .await
        .unwrap();

    let (status, body) = http_json(
        addr,
        "GET",
        "/api/v1/webrtc/ice-servers",
        Some(&alice.token),
        None,
    )
    .await;
    assert_eq!(status, 200, "coturn HMAC ice-servers failed: {body}");
    let ice_resp: WebRtcIceServersResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(ice_resp.ice_servers.len(), 2);
    assert_eq!(
        ice_resp.ice_servers[0].urls,
        vec!["stun:turn.cn.example.invalid:3478"]
    );
    assert_eq!(
        ice_resp.ice_servers[1].urls,
        vec![
            "turn:turn.cn.example.invalid:3478?transport=udp",
            "turns:turn.cn.example.invalid:5349?transport=tcp",
        ]
    );
    let username = ice_resp.ice_servers[1]
        .username
        .as_deref()
        .expect("HMAC username must be set");
    let credential = ice_resp.ice_servers[1]
        .credential
        .as_deref()
        .expect("HMAC credential must be set");
    assert!(
        username.ends_with(":hmac_alice"),
        "expected `<expiry>:hmac_alice`, got `{username}`"
    );
    let expected_cred = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        remoters_server::turn::hmac_sha1(b"e2e-coturn-shared-secret", username.as_bytes()),
    );
    assert_eq!(credential, expected_cred);

    server.shutdown().await;
}
