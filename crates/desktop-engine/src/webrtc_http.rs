use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
};

use remoters_core::{
    network::is_allowed_ip,
    session::{
        CODEC_BIT_H264, CODEC_BIT_HEVC, CodecPreference, DisplayPreference, StreamPreference,
        webrtc::{
            DebugHttpHandler, IncomingWebRtcOffer, PendingWebRtcPeer, WebRtcHttpServer,
            WebRtcOfferError, WebRtcOfferRequest, WebRtcStaticAsset, offer_supports_codec,
        },
    },
    video::{Codec, Format},
};
use tokio::sync::mpsc;

pub const STATIC_ASSETS: &[WebRtcStaticAsset] = &[
    WebRtcStaticAsset {
        path: "/",
        content_type: "text/html; charset=utf-8",
        body: include_str!("../../../web/dist/index.html").as_bytes(),
    },
    WebRtcStaticAsset {
        path: "/app.css",
        content_type: "text/css; charset=utf-8",
        body: include_str!("../../../web/dist/app.css").as_bytes(),
    },
    WebRtcStaticAsset {
        path: "/app.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("../../../web/dist/app.js").as_bytes(),
    },
    WebRtcStaticAsset {
        path: "/manifest.webmanifest",
        content_type: "application/manifest+json; charset=utf-8",
        body: include_str!("../../../web/dist/manifest.webmanifest").as_bytes(),
    },
    WebRtcStaticAsset {
        path: "/icon.svg",
        content_type: "image/svg+xml",
        body: include_str!("../../../web/dist/icon.svg").as_bytes(),
    },
];

/// Starts the host's lightweight HTTP/1.1 WebRTC signaling & PWA server on `quic_ip:(quic_port + 1)`.
/// Logs non-fatally if `port + 1` is unavailable so QUIC sharing is never disrupted.
pub fn start_signaling_server(
    quic_address: SocketAddrV4,
    pairing_code: String,
    preview_display_id: Option<u32>,
) -> Option<(WebRtcHttpServer, mpsc::Receiver<IncomingWebRtcOffer>)> {
    let Some(http_port) = quic_address.port().checked_add(1) else {
        eprintln!(
            "WebRTC HTTP signaling skipped: QUIC port {} has no port + 1.",
            quic_address.port()
        );
        return None;
    };
    let http_addr = SocketAddrV4::new(*quic_address.ip(), http_port);
    let debug_handler: DebugHttpHandler = Arc::new(|path| match path {
        "/api/debug/stats" => Some(crate::debug::host_stats_json()),
        "/api/debug/events" => Some(crate::debug::host_events_json()),
        "/api/debug/viewer" => Some(crate::debug::viewer_stats_json()),
        _ => None,
    });
    let preview_handler: remoters_core::session::webrtc::PreviewHttpHandler =
        Arc::new(move || crate::preview_capture::capture_host_preview_png(preview_display_id));
    match WebRtcHttpServer::bind_with_handlers(
        http_addr,
        pairing_code,
        STATIC_ASSETS,
        Some(debug_handler),
        Some(preview_handler),
    ) {
        Ok(pair) => Some(pair),
        Err(error) => {
            eprintln!(
                "WebRTC HTTP signaling unavailable on {http_addr}: {error:#}; continuing with QUIC only."
            );
            None
        }
    }
}

/// Starts a loopback-only HTTP debug server (`127.0.0.1:47823`, overridden by
/// `REMOTERS_VIEWER_DEBUG_PORT`, `0` disables) serving viewer + local debug streams.
pub fn start_viewer_debug_server() -> Option<WebRtcHttpServer> {
    let port = match std::env::var("REMOTERS_VIEWER_DEBUG_PORT") {
        Ok(raw) => match raw.trim().parse::<u16>() {
            Ok(0) => return None,
            Ok(p) => p,
            Err(_) => 47823,
        },
        Err(_) => 47823,
    };
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let debug_handler: DebugHttpHandler = Arc::new(|path| match path {
        "/api/debug/viewer" => Some(crate::debug::viewer_stats_json()),
        "/api/debug/stats" => Some(crate::debug::host_stats_json()),
        "/api/debug/events" => Some(crate::debug::host_events_json()),
        _ => None,
    });
    match WebRtcHttpServer::bind_with_debug(addr, String::new(), &[], Some(debug_handler)) {
        Ok((server, _offers)) => Some(server),
        Err(error) => {
            eprintln!("Viewer debug HTTP server unavailable on {addr}: {error:#}");
            None
        }
    }
}

/// Collects local LAN/VPN IPv4 host candidates for WebRTC ICE, prioritizing `listen_ip`.
pub fn collect_candidate_ipv4s(listen_ip: Ipv4Addr) -> Vec<Ipv4Addr> {
    if listen_ip.is_loopback() {
        return vec![listen_ip];
    }
    let mut candidates = Vec::new();
    if !listen_ip.is_unspecified() && is_allowed_ip(listen_ip) {
        candidates.push(listen_ip);
    }
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let IpAddr::V4(ip) = iface.ip()
                && !ip.is_loopback()
                && !ip.is_unspecified()
                && is_allowed_ip(ip)
                && !candidates.contains(&ip)
            {
                candidates.push(ip);
            }
        }
    }
    if !candidates.contains(&Ipv4Addr::LOCALHOST) {
        candidates.push(Ipv4Addr::LOCALHOST);
    }
    candidates
}

/// Computes a balanced default WebRTC Auto bitrate (Mbps) so browser sessions
/// stay crisp without saturating Wi-Fi/NetBird SRTP queues.
pub fn default_webrtc_auto_bitrate_mbps(width: Option<u32>, height: Option<u32>) -> u16 {
    let pixels = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => u64::from(w) * u64::from(h),
        _ => return 12,
    };
    if pixels <= 1920 * 1080 {
        12
    } else if pixels <= 2560 * 1600 {
        18
    } else {
        25
    }
}

/// Converts a validated browser `POST /api/webrtc/offer` request into a `PendingWebRtcPeer`
/// with Safari-safe codec negotiation (H.264 default for `"auto"`/`"h264"`, HEVC when explicitly
/// requested and supported by both browser SDP and host encoder, never AV1/HDR).
pub fn parse_webrtc_offer(
    peer_address: SocketAddr,
    req: &WebRtcOfferRequest,
) -> Result<PendingWebRtcPeer, WebRtcOfferError> {
    parse_webrtc_offer_with_host_hevc(peer_address, req, crate::codec::supports_hevc_encode())
}

fn parse_webrtc_offer_with_host_hevc(
    peer_address: SocketAddr,
    req: &WebRtcOfferRequest,
    host_supports_hevc: bool,
) -> Result<PendingWebRtcPeer, WebRtcOfferError> {
    let max_fps = req
        .max_fps
        .filter(|&fps| fps > 0)
        .map(|fps| fps.clamp(30, remoters_core::video::MAX_FPS));
    let display = match (req.width, req.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let fps = max_fps.unwrap_or(60);
            Some(DisplayPreference::normalized(w, h, fps).map_err(|err| {
                WebRtcOfferError::bad_request(format!("Invalid display size: {err}"))
            })?)
        }
        (None, None) | (Some(0), _) | (_, Some(0)) => None,
        _ => {
            return Err(WebRtcOfferError::bad_request(
                "Both width and height must be provided when specifying a resolution.",
            ));
        }
    };

    let target_bitrate_mbps = Some(
        req.bitrate_mbps
            .filter(|&mbps| mbps > 0)
            .map(|mbps| mbps.clamp(5, 150))
            .unwrap_or_else(|| {
                default_webrtc_auto_bitrate_mbps(
                    display.map(|d| u32::from(d.width)),
                    display.map(|d| u32::from(d.height)),
                )
            }),
    );

    let requested = match req
        .codec
        .as_deref()
        .map(str::trim)
        .unwrap_or("auto")
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "auto" => CodecPreference::Auto,
        "h264" | "avc" => CodecPreference::H264,
        "hevc" | "h265" => CodecPreference::Hevc,
        other => {
            return Err(WebRtcOfferError::bad_request(format!(
                "Unsupported WebRTC codec '{other}'; expected auto, h264, or hevc."
            )));
        }
    };

    let offer_h264 = offer_supports_codec(&req.sdp, Codec::H264);
    let offer_hevc = offer_supports_codec(&req.sdp, Codec::Hevc);
    if !offer_h264 && !offer_hevc {
        return Err(WebRtcOfferError::conflict(
            "Browser SDP offer does not advertise H.264 or HEVC video.",
        ));
    }

    let (codec_pref, supported_codecs) = match requested {
        CodecPreference::Hevc if offer_hevc && host_supports_hevc => (
            CodecPreference::Hevc,
            CODEC_BIT_HEVC | if offer_h264 { CODEC_BIT_H264 } else { 0 },
        ),
        CodecPreference::Auto | CodecPreference::H264 | CodecPreference::Hevc if offer_h264 => {
            (CodecPreference::H264, CODEC_BIT_H264)
        }
        _ if offer_hevc && host_supports_hevc => (CodecPreference::Hevc, CODEC_BIT_HEVC),
        _ => {
            return Err(WebRtcOfferError::conflict(
                "Host encoder cannot satisfy the codecs offered by this browser.",
            ));
        }
    };

    let stream_preference =
        StreamPreference::new(display, codec_pref, max_fps, target_bitrate_mbps)
            .map_err(|err| {
                WebRtcOfferError::bad_request(format!("Invalid stream preference: {err}"))
            })?
            .with_supported_codecs(supported_codecs)
            .with_hdr(false);

    Ok(
        PendingWebRtcPeer::new(req.sdp.clone(), peer_address, stream_preference)
            .with_view_only(req.view_only)
            .with_ice_servers(req.ice_servers.clone())
            .with_allow_public_peers(req.allow_public_peers),
    )
}

/// Checks whether a newly arriving browser WebRTC viewer can join an already-active broadcast.
pub fn check_active_broadcast_compatible(
    active_format: Format,
    offer_sdp: &str,
) -> Result<(), WebRtcOfferError> {
    if active_format.hdr {
        return Err(WebRtcOfferError::conflict(
            "Active broadcast uses HDR, which is incompatible with browser WebRTC viewers.",
        ));
    }
    if !matches!(active_format.codec, Codec::H264 | Codec::Hevc) {
        return Err(WebRtcOfferError::conflict(
            "Active broadcast uses AV1, which is incompatible with browser WebRTC viewers.",
        ));
    }
    if !offer_supports_codec(offer_sdp, active_format.codec) {
        return Err(WebRtcOfferError::conflict(format!(
            "Browser SDP offer does not support the active {:?} broadcast.",
            active_format.codec
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

    use remoters_core::{
        session::{CODEC_BIT_H264, CODEC_BIT_HEVC, CodecPreference, webrtc::WebRtcOfferRequest},
        video::{Codec, Format},
    };

    use super::{
        STATIC_ASSETS, check_active_broadcast_compatible, collect_candidate_ipv4s,
        default_webrtc_auto_bitrate_mbps, parse_webrtc_offer_with_host_hevc,
    };

    const OFFER_H264_AND_HEVC: &str = concat!(
        "v=0\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 98\r\n",
        "a=rtpmap:96 H264/90000\r\n",
        "a=rtpmap:98 H265/90000\r\n",
    );

    const OFFER_H264_ONLY: &str = concat!(
        "v=0\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n",
        "a=rtpmap:96 H264/90000\r\n",
    );

    fn sample_req(sdp: &str, codec: Option<&str>) -> WebRtcOfferRequest {
        WebRtcOfferRequest {
            code: "dummy".to_owned(),
            sdp: sdp.to_owned(),
            width: Some(2656),
            height: Some(1220),
            max_fps: Some(60),
            codec: codec.map(str::to_owned),
            bitrate_mbps: Some(50),
            view_only: false,
            ice_servers: Vec::new(),
            allow_public_peers: false,
        }
    }

    #[test]
    fn candidates_respect_loopback_and_include_listen_ip_first() {
        assert_eq!(
            collect_candidate_ipv4s(Ipv4Addr::LOCALHOST),
            vec![Ipv4Addr::LOCALHOST]
        );
        let lan = Ipv4Addr::new(192, 168, 1, 20);
        let cands = collect_candidate_ipv4s(lan);
        assert_eq!(cands.first().copied(), Some(lan));
        assert!(cands.contains(&Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn offer_parsing_prefers_h264_for_auto_and_hevc_only_when_requested() {
        let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 12345));

        let auto_peer = parse_webrtc_offer_with_host_hevc(
            peer,
            &sample_req(OFFER_H264_AND_HEVC, Some("auto")),
            true,
        )
        .unwrap();
        let pref = auto_peer.stream_preference();
        assert_eq!(pref.codec, CodecPreference::H264);
        assert_eq!(pref.supported_codecs, CODEC_BIT_H264);
        assert!(!pref.hdr);
        assert_eq!(pref.display.unwrap().width, 2656);
        assert_eq!(pref.display.unwrap().height, 1220);
        assert_eq!(pref.target_bitrate_mbps, Some(50));

        let hevc_peer = parse_webrtc_offer_with_host_hevc(
            peer,
            &sample_req(OFFER_H264_AND_HEVC, Some("hevc")),
            true,
        )
        .unwrap();
        assert_eq!(hevc_peer.stream_preference().codec, CodecPreference::Hevc);
        assert_eq!(
            hevc_peer.stream_preference().supported_codecs,
            CODEC_BIT_H264 | CODEC_BIT_HEVC
        );

        // Requesting HEVC when browser only offers H.264 falls back cleanly to H.264.
        let fallback_peer = parse_webrtc_offer_with_host_hevc(
            peer,
            &sample_req(OFFER_H264_ONLY, Some("hevc")),
            true,
        )
        .unwrap();
        assert_eq!(
            fallback_peer.stream_preference().codec,
            CodecPreference::H264
        );

        // Requesting AV1 is rejected with 400.
        let av1_err = parse_webrtc_offer_with_host_hevc(
            peer,
            &sample_req(OFFER_H264_AND_HEVC, Some("av1")),
            true,
        )
        .err()
        .unwrap();
        assert_eq!(av1_err.status, 400);
    }

    #[test]
    fn active_broadcast_compatibility_enforces_sdr_and_h264_or_hevc() {
        let h264_sdr = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let hevc_sdr = Format {
            codec: Codec::Hevc,
            ..h264_sdr
        };
        let hevc_hdr = Format {
            codec: Codec::Hevc,
            hdr: true,
            ..h264_sdr
        };
        let av1_sdr = Format {
            codec: Codec::Av1,
            ..h264_sdr
        };

        assert!(check_active_broadcast_compatible(h264_sdr, OFFER_H264_ONLY).is_ok());
        assert!(check_active_broadcast_compatible(hevc_sdr, OFFER_H264_AND_HEVC).is_ok());
        assert_eq!(
            check_active_broadcast_compatible(hevc_sdr, OFFER_H264_ONLY)
                .unwrap_err()
                .status,
            409
        );
        assert_eq!(
            check_active_broadcast_compatible(hevc_hdr, OFFER_H264_AND_HEVC)
                .unwrap_err()
                .status,
            409
        );
        assert_eq!(
            check_active_broadcast_compatible(av1_sdr, OFFER_H264_AND_HEVC)
                .unwrap_err()
                .status,
            409
        );
    }

    #[test]
    fn static_pwa_assets_are_embedded() {
        let paths: Vec<&str> = STATIC_ASSETS.iter().map(|a| a.path).collect();
        assert_eq!(
            paths,
            vec![
                "/",
                "/app.css",
                "/app.js",
                "/manifest.webmanifest",
                "/icon.svg"
            ]
        );
        for asset in STATIC_ASSETS {
            assert!(!asset.body.is_empty(), "empty asset {}", asset.path);
        }
    }

    #[test]
    fn default_webrtc_auto_bitrate_caps_reasonably_by_resolution() {
        assert_eq!(default_webrtc_auto_bitrate_mbps(None, None), 12);
        assert_eq!(default_webrtc_auto_bitrate_mbps(Some(1920), Some(1080)), 12);
        assert_eq!(default_webrtc_auto_bitrate_mbps(Some(2560), Some(1440)), 18);
        assert_eq!(default_webrtc_auto_bitrate_mbps(Some(2560), Some(1600)), 18);
        assert_eq!(default_webrtc_auto_bitrate_mbps(Some(3840), Some(2160)), 25);

        let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 12345));

        let mut req_2656 = sample_req(OFFER_H264_AND_HEVC, Some("auto"));
        req_2656.bitrate_mbps = None;
        let parsed_2656 = parse_webrtc_offer_with_host_hevc(peer, &req_2656, true).unwrap();
        assert_eq!(
            parsed_2656.stream_preference().target_bitrate_mbps,
            Some(18)
        );

        let mut req_none = sample_req(OFFER_H264_AND_HEVC, Some("auto"));
        req_none.width = None;
        req_none.height = None;
        req_none.bitrate_mbps = None;
        let parsed_none = parse_webrtc_offer_with_host_hevc(peer, &req_none, true).unwrap();
        assert_eq!(
            parsed_none.stream_preference().target_bitrate_mbps,
            Some(12)
        );

        let explicit = parse_webrtc_offer_with_host_hevc(
            peer,
            &sample_req(OFFER_H264_AND_HEVC, Some("auto")),
            true,
        )
        .unwrap();
        assert_eq!(explicit.stream_preference().target_bitrate_mbps, Some(50));
        assert!(!explicit.view_only());

        let mut view_only_req = sample_req(OFFER_H264_AND_HEVC, Some("auto"));
        view_only_req.view_only = true;
        let parsed_view_only =
            parse_webrtc_offer_with_host_hevc(peer, &view_only_req, true).unwrap();
        assert!(parsed_view_only.view_only());
    }
}
