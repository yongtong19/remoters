use std::time::{Duration, Instant};

use remoters_core::{
    account::{AccountUser, AuthSession, DeviceRecord},
    video::Format,
};
use serde::Serialize;

use crate::input::codec_label;

#[derive(Debug, Serialize)]
struct ErrorResponse {
    ok: bool,
    error: String,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Debug, Serialize)]
struct AuthUserDto {
    id: String,
    username: String,
    display_name: Option<String>,
}

impl From<AccountUser> for AuthUserDto {
    fn from(user: AccountUser) -> Self {
        Self {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
        }
    }
}

#[derive(Debug, Serialize)]
struct AuthResponse {
    ok: bool,
    token: String,
    user: AuthUserDto,
}

#[derive(Debug, Serialize)]
struct DevicesOkResponse {
    ok: bool,
    devices: Vec<DeviceRecord>,
}

#[derive(Debug, Serialize)]
pub(crate) struct DiscoveredHostDto {
    pub(crate) instance_id: u64,
    pub(crate) address: String,
    pub(crate) host_name: String,
    pub(crate) platform: String,
    pub(crate) display_label: String,
    pub(crate) view_only: bool,
}

#[derive(Debug, Serialize)]
struct DiscoveryOkResponse {
    ok: bool,
    hosts: Vec<DiscoveredHostDto>,
}

const ROLLING_SAMPLE_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TransportSnapshot {
    pub(crate) rtt: Duration,
    pub(crate) lost_packets: u64,
    pub(crate) udp_video_active: bool,
    pub(crate) supports_rfi: bool,
    pub(crate) fec_recovered_frames: u64,
    pub(crate) fec_erased_frames: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionStatsDto {
    ok: bool,
    width: u16,
    height: u16,
    target_fps: u16,
    codec: &'static str,
    hdr: bool,
    fps: f64,
    video_bps: f64,
    rtt_ms: f64,
    rtt_p95_ms: f64,
    encode_ms: f64,
    encode_p95_ms: f64,
    e2e_ms: f64,
    e2e_p95_ms: f64,
    jitter_ms: f64,
    lost_packets: u64,
    udp_video_active: bool,
    supports_rfi: bool,
    rfi_recovery_frames: u64,
    fec_recovered_frames: u64,
    fec_erased_frames: u64,
}

pub(crate) fn error_json(error: impl std::fmt::Display) -> String {
    serde_json::to_string(&ErrorResponse {
        ok: false,
        error: format!("{error:#}"),
    })
    .unwrap_or_else(|_| r#"{"ok":false,"error":"Serialization failed."}"#.to_owned())
}

pub(crate) fn auth_success_json(session: AuthSession) -> String {
    serde_json::to_string(&AuthResponse {
        ok: true,
        token: session.token,
        user: session.user.into(),
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn devices_success_json(devices: Vec<DeviceRecord>) -> String {
    serde_json::to_string(&DevicesOkResponse { ok: true, devices })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn ok_json() -> String {
    serde_json::to_string(&OkResponse { ok: true }).unwrap_or_else(|_| r#"{"ok":true}"#.to_owned())
}

pub(crate) fn discovery_success_json(hosts: Vec<DiscoveredHostDto>) -> String {
    serde_json::to_string(&DiscoveryOkResponse { ok: true, hosts })
        .unwrap_or_else(|error| error_json(error))
}

struct SampleRing {
    samples: [u64; ROLLING_SAMPLE_CAPACITY],
    len: usize,
    next: usize,
}

impl SampleRing {
    const fn new() -> Self {
        Self {
            samples: [0; ROLLING_SAMPLE_CAPACITY],
            len: 0,
            next: 0,
        }
    }

    fn push(&mut self, value_us: u64) {
        self.samples[self.next] = value_us;
        self.next = (self.next + 1) % ROLLING_SAMPLE_CAPACITY;
        if self.len < ROLLING_SAMPLE_CAPACITY {
            self.len += 1;
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn p95_ms(&self) -> f64 {
        if self.len == 0 {
            return 0.0;
        }
        let mut sorted = [0u64; ROLLING_SAMPLE_CAPACITY];
        sorted[..self.len].copy_from_slice(&self.samples[..self.len]);
        sorted[..self.len].sort_unstable();
        let idx = (self.len * 95)
            .div_ceil(100)
            .saturating_sub(1)
            .min(self.len - 1);
        sorted[idx] as f64 / 1000.0
    }

    fn jitter_ms(&self) -> f64 {
        if self.len < 2 {
            return 0.0;
        }
        let start = if self.len == ROLLING_SAMPLE_CAPACITY {
            self.next
        } else {
            0
        };
        let mut diff_sum = 0u64;
        let mut prev = self.samples[start];
        for i in 1..self.len {
            let curr = self.samples[(start + i) % ROLLING_SAMPLE_CAPACITY];
            diff_sum = diff_sum.saturating_add(curr.abs_diff(prev));
            prev = curr;
        }
        (diff_sum as f64 / (self.len - 1) as f64) / 1000.0
    }
}

pub(crate) struct StatsAccumulator {
    format: Format,
    window_start: Instant,
    frames: u64,
    video_bytes: u64,
    rfi_recovery_frames: u64,
    encode_us_sum: u64,
    encode_samples: u64,
    e2e_us_sum: u64,
    e2e_samples: u64,
    encode_ring: SampleRing,
    rtt_ring: SampleRing,
    e2e_ring: SampleRing,
    last_encode_ms: f64,
    last_encode_p95_ms: f64,
    last_rtt_p95_ms: f64,
    last_e2e_ms: f64,
    last_e2e_p95_ms: f64,
    last_jitter_ms: f64,
}

impl StatsAccumulator {
    pub(crate) fn new(format: Format) -> Self {
        Self {
            format,
            window_start: Instant::now(),
            frames: 0,
            video_bytes: 0,
            rfi_recovery_frames: 0,
            encode_us_sum: 0,
            encode_samples: 0,
            e2e_us_sum: 0,
            e2e_samples: 0,
            encode_ring: SampleRing::new(),
            rtt_ring: SampleRing::new(),
            e2e_ring: SampleRing::new(),
            last_encode_ms: 0.0,
            last_encode_p95_ms: 0.0,
            last_rtt_p95_ms: 0.0,
            last_e2e_ms: 0.0,
            last_e2e_p95_ms: 0.0,
            last_jitter_ms: 0.0,
        }
    }

    pub(crate) fn record_frame(
        &mut self,
        bytes: usize,
        host_latency_us: u32,
        rtt: Duration,
        rfi_recovery: bool,
    ) {
        self.frames += 1;
        self.video_bytes += bytes as u64;
        if rfi_recovery {
            self.rfi_recovery_frames = self.rfi_recovery_frames.saturating_add(1);
        }
        let host = u64::from(host_latency_us);
        if host > 0 {
            self.encode_us_sum += host;
            self.encode_samples += 1;
            self.encode_ring.push(host);
        }
        let rtt_us = rtt.as_micros() as u64;
        if rtt_us > 0 {
            self.rtt_ring.push(rtt_us);
        }
        let one_way_us = rtt_us / 2;
        let total_us = host.saturating_add(one_way_us);
        self.e2e_us_sum += total_us;
        self.e2e_samples += 1;
        self.e2e_ring.push(total_us);
    }

    pub(crate) fn flush_json(&mut self, now: Instant, transport: TransportSnapshot) -> String {
        let elapsed = now.saturating_duration_since(self.window_start);
        let secs = elapsed.as_secs_f64().max(0.001);
        let fps = self.frames as f64 / secs;
        let video_bps = (self.video_bytes as f64 * 8.0) / secs;
        let rtt_us = transport.rtt.as_micros() as u64;
        if self.frames == 0 && rtt_us > 0 {
            self.rtt_ring.push(rtt_us);
        }
        if self.encode_samples > 0 {
            self.last_encode_ms = (self.encode_us_sum as f64 / self.encode_samples as f64) / 1000.0;
        }
        if !self.encode_ring.is_empty() {
            self.last_encode_p95_ms = self.encode_ring.p95_ms();
        }
        if !self.rtt_ring.is_empty() {
            self.last_rtt_p95_ms = self.rtt_ring.p95_ms();
        }
        if self.e2e_samples > 0 {
            self.last_e2e_ms = (self.e2e_us_sum as f64 / self.e2e_samples as f64) / 1000.0;
        }
        if !self.e2e_ring.is_empty() {
            self.last_e2e_p95_ms = self.e2e_ring.p95_ms();
            self.last_jitter_ms = self.e2e_ring.jitter_ms();
        }

        self.window_start = now;
        self.frames = 0;
        self.video_bytes = 0;
        self.encode_us_sum = 0;
        self.encode_samples = 0;
        self.e2e_us_sum = 0;
        self.e2e_samples = 0;

        let dto = SessionStatsDto {
            ok: true,
            width: self.format.width,
            height: self.format.height,
            target_fps: self.format.frames_per_second,
            codec: codec_label(self.format.codec),
            hdr: self.format.hdr,
            fps,
            video_bps,
            rtt_ms: transport.rtt.as_secs_f64() * 1000.0,
            rtt_p95_ms: self.last_rtt_p95_ms,
            encode_ms: self.last_encode_ms,
            encode_p95_ms: self.last_encode_p95_ms,
            e2e_ms: self.last_e2e_ms,
            e2e_p95_ms: self.last_e2e_p95_ms,
            jitter_ms: self.last_jitter_ms,
            lost_packets: transport.lost_packets,
            udp_video_active: transport.udp_video_active,
            supports_rfi: transport.supports_rfi,
            rfi_recovery_frames: self.rfi_recovery_frames,
            fec_recovered_frames: transport.fec_recovered_frames,
            fec_erased_frames: transport.fec_erased_frames,
        };
        serde_json::to_string(&dto).unwrap_or_else(|error| error_json(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoters_core::video::Codec;
    use serde_json::Value;

    #[test]
    fn account_and_discovery_json_serialization() {
        let err: Value = serde_json::from_str(&error_json("bad password")).unwrap();
        assert_eq!(err["ok"], false);
        assert_eq!(err["error"], "bad password");

        let ok: Value = serde_json::from_str(&ok_json()).unwrap();
        assert_eq!(ok["ok"], true);

        let auth = auth_success_json(AuthSession {
            token: "tok_123".into(),
            user: AccountUser {
                id: "u1".into(),
                username: "alice".into(),
                display_name: Some("Alice".into()),
                created_at_unix_ms: 42,
            },
            expires_at_unix_ms: None,
        });
        let auth_val: Value = serde_json::from_str(&auth).unwrap();
        assert_eq!(auth_val["ok"], true);
        assert_eq!(auth_val["token"], "tok_123");
        assert_eq!(auth_val["user"]["id"], "u1");
        assert_eq!(auth_val["user"]["username"], "alice");
        assert_eq!(auth_val["user"]["display_name"], "Alice");

        let devices = devices_success_json(vec![DeviceRecord {
            device_id: "dev1".into(),
            name: "Studio Mac".into(),
            platform: "macOS".into(),
            host_address: Some("192.168.1.50:47821".into()),
            pairing_code: Some("abc".into()),
            sharing: true,
            view_only: false,
            display_label: "2560x1440".into(),
            last_seen_unix_ms: 1700000000,
            online: true,
        }]);
        let dev_val: Value = serde_json::from_str(&devices).unwrap();
        assert_eq!(dev_val["ok"], true);
        assert_eq!(dev_val["devices"][0]["device_id"], "dev1");
        assert_eq!(dev_val["devices"][0]["online"], true);

        let disc = discovery_success_json(vec![DiscoveredHostDto {
            instance_id: 99,
            address: "192.168.1.20:47821".into(),
            host_name: "Gaming-PC".into(),
            platform: "Windows".into(),
            display_label: "Primary".into(),
            view_only: true,
        }]);
        let disc_val: Value = serde_json::from_str(&disc).unwrap();
        assert_eq!(disc_val["ok"], true);
        assert_eq!(disc_val["hosts"][0]["instance_id"], 99);
        assert_eq!(disc_val["hosts"][0]["view_only"], true);
    }

    #[test]
    fn stats_json_uses_expected_camel_case_fields() {
        let mut stats = StatsAccumulator::new(Format {
            codec: Codec::Hevc,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        });
        let t0 = stats.window_start;
        stats.record_frame(125_000, 4_500, Duration::from_millis(12), true);
        let json = stats.flush_json(
            t0 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(12),
                lost_packets: 3,
                udp_video_active: true,
                supports_rfi: true,
                fec_recovered_frames: 4,
                fec_erased_frames: 1,
            },
        );
        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["width"], 1920);
        assert_eq!(parsed["height"], 1080);
        assert_eq!(parsed["targetFps"], 60);
        assert_eq!(parsed["codec"], "HEVC");
        assert_eq!(parsed["hdr"], false);
        assert_eq!(parsed["lostPackets"], 3);
        assert_eq!(parsed["udpVideoActive"], true);
        assert_eq!(parsed["supportsRfi"], true);
        assert_eq!(parsed["rfiRecoveryFrames"], 1);
        assert_eq!(parsed["fecRecoveredFrames"], 4);
        assert_eq!(parsed["fecErasedFrames"], 1);
        assert!((parsed["fps"].as_f64().unwrap() - 2.0).abs() < 0.01);
        assert!((parsed["videoBps"].as_f64().unwrap() - 2_000_000.0).abs() < 1.0);
        assert!((parsed["rttMs"].as_f64().unwrap() - 12.0).abs() < 0.01);
        assert!((parsed["rttP95Ms"].as_f64().unwrap() - 12.0).abs() < 0.01);
        assert!((parsed["encodeMs"].as_f64().unwrap() - 4.5).abs() < 0.01);
        assert!((parsed["encodeP95Ms"].as_f64().unwrap() - 4.5).abs() < 0.01);
        assert!((parsed["e2eMs"].as_f64().unwrap() - 10.5).abs() < 0.01);
        assert!((parsed["e2eP95Ms"].as_f64().unwrap() - 10.5).abs() < 0.01);
        assert!((parsed["jitterMs"].as_f64().unwrap() - 0.0).abs() < 0.01);

        let mut av1_hdr_stats = StatsAccumulator::new(Format {
            codec: Codec::Av1,
            width: 2400,
            height: 1080,
            frames_per_second: 120,
            hdr: true,
        });
        let t1 = av1_hdr_stats.window_start;
        av1_hdr_stats.record_frame(200_000, 2_000, Duration::from_millis(6), false);
        let av1_json = av1_hdr_stats.flush_json(
            t1 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(6),
                lost_packets: 0,
                udp_video_active: false,
                supports_rfi: false,
                fec_recovered_frames: 0,
                fec_erased_frames: 0,
            },
        );
        let av1_parsed: Value = serde_json::from_str(&av1_json).unwrap();
        assert_eq!(av1_parsed["codec"], "AV1");
        assert_eq!(av1_parsed["hdr"], true);
        assert_eq!(av1_parsed["udpVideoActive"], false);
        assert_eq!(av1_parsed["supportsRfi"], false);
        assert_eq!(av1_parsed["rfiRecoveryFrames"], 0);
    }

    #[test]
    fn sample_ring_and_stats_accumulator_compute_rolling_p95_and_jitter() {
        let mut ring = SampleRing::new();
        assert_eq!(ring.p95_ms(), 0.0);
        assert_eq!(ring.jitter_ms(), 0.0);

        for _ in 0..19 {
            ring.push(10_000);
        }
        ring.push(30_000);
        assert!((ring.p95_ms() - 10.0).abs() < 0.01);
        ring.push(30_000);
        assert!((ring.p95_ms() - 30.0).abs() < 0.01);

        // Wrap around past ROLLING_SAMPLE_CAPACITY with alternating 8ms / 12ms samples.
        for i in 0..200 {
            ring.push(if i % 2 == 0 { 8_000 } else { 12_000 });
        }
        assert!((ring.p95_ms() - 12.0).abs() < 0.01);
        assert!((ring.jitter_ms() - 4.0).abs() < 0.01);

        let mut stats = StatsAccumulator::new(Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        });
        let t0 = stats.window_start;
        for i in 0..20 {
            let spike = i >= 18;
            let host_us = if spike { 8_000 } else { 2_000 };
            let rtt = Duration::from_millis(if spike { 16 } else { 4 });
            stats.record_frame(40_000, host_us, rtt, false);
        }
        let json = stats.flush_json(
            t0 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(4),
                lost_packets: 1,
                ..TransportSnapshot::default()
            },
        );
        let parsed: Value = serde_json::from_str(&json).unwrap();
        // Steady: host=2ms, rtt=4ms (one-way 2ms) -> e2e=4ms
        // Spike (2 of 20): host=8ms, rtt=16ms (one-way 8ms) -> e2e=16ms
        assert!((parsed["encodeMs"].as_f64().unwrap() - 2.6).abs() < 0.01);
        assert!((parsed["encodeP95Ms"].as_f64().unwrap() - 8.0).abs() < 0.01);
        assert!((parsed["rttP95Ms"].as_f64().unwrap() - 16.0).abs() < 0.01);
        assert!((parsed["e2eMs"].as_f64().unwrap() - 5.2).abs() < 0.01);
        assert!((parsed["e2eP95Ms"].as_f64().unwrap() - 16.0).abs() < 0.01);
        // Single transition 4ms -> 16ms over 19 intervals = 12 / 19 ms jitter.
        assert!((parsed["jitterMs"].as_f64().unwrap() - (12.0 / 19.0)).abs() < 0.02);
    }
}
