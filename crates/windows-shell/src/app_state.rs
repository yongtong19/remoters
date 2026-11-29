use crate::{
    cli::{LocaleId, ThemeMode},
    video_math::CoherenceRect,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HomeWorkspace {
    #[default]
    DeviceDetail,
    Connect,
    Share,
    KvmSidecar,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SessionStatus {
    Connecting,
    #[default]
    Live,
    Reconnecting,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ServiceStatus {
    #[default]
    NotInstalled,
    Stopped,
    Running,
}

#[derive(Clone, Debug)]
pub struct DeviceItem {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub address: String,
    pub masked_code: String,
    pub display_label: String,
    pub group_name: String,
    pub encoder: String,
    pub online: bool,
    pub sharing: bool,
    pub view_only: bool,
    pub is_nearby: bool,
}

#[derive(Clone, Debug)]
pub struct SessionTelemetry {
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub codec: String,
    pub fps: f32,
    pub video_mbps: f32,
    pub e2e_ms: f32,
    pub encode_ms: f32,
    pub decode_ms: f32,
    pub rtt_ms: f32,
}

impl Default for SessionTelemetry {
    fn default() -> Self {
        Self {
            width: 2560,
            height: 1440,
            target_fps: 120,
            codec: "HEVC 4:4:4".to_owned(),
            fps: 119.6,
            video_mbps: 34.2,
            e2e_ms: 6.8,
            encode_ms: 2.1,
            decode_ms: 1.4,
            rtt_ms: 2.9,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReplayState {
    pub active: bool,
    pub playing: bool,
    pub behind_live_secs: f32,
    pub window_secs: f32,
    pub progress: f32,
    pub keyframe_ticks: Vec<f32>,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self {
            active: false,
            playing: false,
            behind_live_secs: 14.2,
            window_secs: 60.0,
            progress: 0.76,
            keyframe_ticks: vec![0.10, 0.28, 0.46, 0.64, 0.82],
        }
    }
}

#[derive(Clone, Debug)]
pub struct CoherenceWindowItem {
    pub window_id: u64,
    pub title: String,
    pub app_name: String,
    pub bounds: CoherenceRect,
    pub is_popup: bool,
    pub is_focused: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TransferToast {
    pub active: bool,
    pub file_name: String,
    pub progress: f32,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct ApprovalModalState {
    pub open: bool,
    pub request_id: String,
    pub requester: String,
    pub source_ip: String,
    pub view_only_requested: bool,
    pub remaining_secs: u32,
    pub total_secs: u32,
}

impl Default for ApprovalModalState {
    fn default() -> Self {
        Self {
            open: false,
            request_id: String::new(),
            requester: String::new(),
            source_ip: String::new(),
            view_only_requested: false,
            remaining_secs: 24,
            total_secs: 30,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionTab {
    pub id: u64,
    pub title: String,
    pub address: String,
    pub status: SessionStatus,
    pub can_control: bool,
    pub controlling: bool,
    pub audio_muted: bool,
    pub mic_enabled: bool,
    pub privacy_screen: bool,
    pub static_rgb_enabled: bool,
    pub coherence_enabled: bool,
    pub control_center_open: bool,
    pub stats_hud_pinned: bool,
    pub replay_preset_secs: u32,
    pub synthetic_backdrop: bool,
    pub telemetry: SessionTelemetry,
    pub replay: ReplayState,
    pub coherence_windows: Vec<CoherenceWindowItem>,
    pub transfer: TransferToast,
}

impl SessionTab {
    pub fn new(id: u64, title: impl Into<String>, address: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            address: address.into(),
            status: SessionStatus::Live,
            can_control: true,
            controlling: true,
            audio_muted: false,
            mic_enabled: false,
            privacy_screen: true,
            static_rgb_enabled: true,
            coherence_enabled: false,
            control_center_open: false,
            stats_hud_pinned: false,
            replay_preset_secs: 60,
            synthetic_backdrop: false,
            telemetry: SessionTelemetry::default(),
            replay: ReplayState::default(),
            coherence_windows: Vec::new(),
            transfer: TransferToast::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppState {
    pub theme_mode: ThemeMode,
    pub system_is_dark: bool,
    pub locale: LocaleId,

    /// 0 = Home tab, >0 = active SessionTab::id
    pub active_tab_id: u64,
    pub home_workspace: HomeWorkspace,
    pub selected_device_id: String,

    pub signed_in: bool,
    pub account_name: String,
    pub account_handle: String,

    pub my_devices: Vec<DeviceItem>,
    pub nearby_devices: Vec<DeviceItem>,

    pub connect_address: String,
    pub connect_code: String,

    pub sharing_active: bool,
    pub share_ip: String,
    pub share_port: String,
    pub share_masked_code: String,
    pub service_status: ServiceStatus,

    pub sidecar_active: bool,
    pub sidecar_edge_idx: usize,
    pub soft_kvm_enabled: bool,

    pub sessions: Vec<SessionTab>,
    pub approval: ApprovalModalState,
    pub hovered_hit_id: String,
    pub active_fixture: Option<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::System,
            system_is_dark: false,
            locale: LocaleId::En,
            active_tab_id: 0,
            home_workspace: HomeWorkspace::Connect,
            selected_device_id: String::new(),
            signed_in: false,
            account_name: String::new(),
            account_handle: String::new(),
            my_devices: Vec::new(),
            nearby_devices: Vec::new(),
            connect_address: String::new(),
            connect_code: String::new(),
            sharing_active: false,
            share_ip: "198.51.100.25".to_owned(),
            share_port: "47821".to_owned(),
            share_masked_code: "FXTR-••••-8241".to_owned(),
            service_status: ServiceStatus::NotInstalled,
            sidecar_active: false,
            sidecar_edge_idx: 1,
            soft_kvm_enabled: false,
            sessions: Vec::new(),
            approval: ApprovalModalState::default(),
            hovered_hit_id: String::new(),
            active_fixture: None,
        }
    }
}

impl AppState {
    pub fn active_session(&self) -> Option<&SessionTab> {
        if self.active_tab_id == 0 {
            return None;
        }
        self.sessions.iter().find(|t| t.id == self.active_tab_id)
    }

    pub fn active_session_mut(&mut self) -> Option<&mut SessionTab> {
        let id = self.active_tab_id;
        if id == 0 {
            return None;
        }
        self.sessions.iter_mut().find(|t| t.id == id)
    }

    pub fn selected_device(&self) -> Option<&DeviceItem> {
        self.my_devices
            .iter()
            .chain(self.nearby_devices.iter())
            .find(|d| d.id == self.selected_device_id)
            .or_else(|| self.my_devices.first())
    }

    pub fn apply_fixture(&mut self, scene: &str) {
        self.active_fixture = Some(scene.to_owned());
        self.signed_in = true;
        self.account_name = "Alex Chen".to_owned();
        self.account_handle = "@alex · Studio Team".to_owned();

        // Strictly RFC 5737 documentation IPv4 addresses + masked pairing codes.
        self.my_devices = vec![
            DeviceItem {
                id: "dev-studio-01".to_owned(),
                name: "Studio Mac".to_owned(),
                platform: "macos".to_owned(),
                address: "198.51.100.14:47821".to_owned(),
                masked_code: "FXTR-••••-0001".to_owned(),
                display_label: "Studio Display · 2560 × 1440 · 120 Hz".to_owned(),
                group_name: "Studio".to_owned(),
                encoder: "HEVC 10-bit".to_owned(),
                online: true,
                sharing: true,
                view_only: false,
                is_nearby: false,
            },
            DeviceItem {
                id: "dev-workstation-02".to_owned(),
                name: "Render Workstation".to_owned(),
                platform: "windows".to_owned(),
                address: "198.51.100.28:47821".to_owned(),
                masked_code: "FXTR-••••-0002".to_owned(),
                display_label: "Primary 4K · 3840 × 2160 · 144 Hz".to_owned(),
                group_name: "Studio".to_owned(),
                encoder: "NVENC AV1".to_owned(),
                online: true,
                sharing: true,
                view_only: false,
                is_nearby: false,
            },
            DeviceItem {
                id: "dev-lab-03".to_owned(),
                name: "Lab Server".to_owned(),
                platform: "linux".to_owned(),
                address: "198.51.100.42:47821".to_owned(),
                masked_code: String::new(),
                display_label: "Headless Virtual · 1920 × 1080".to_owned(),
                group_name: "Office".to_owned(),
                encoder: "VAAPI HEVC".to_owned(),
                online: false,
                sharing: false,
                view_only: false,
                is_nearby: false,
            },
        ];

        self.nearby_devices = vec![DeviceItem {
            id: "lan-macbook-01".to_owned(),
            name: "Design MacBook Pro".to_owned(),
            platform: "macos".to_owned(),
            address: "192.0.2.19:47821".to_owned(),
            masked_code: "FXTR-••••-0091".to_owned(),
            display_label: "Liquid Retina XDR · 3024 × 1964".to_owned(),
            group_name: "LAN".to_owned(),
            encoder: "VideoToolbox HEVC".to_owned(),
            online: true,
            sharing: true,
            view_only: false,
            is_nearby: true,
        }];

        self.selected_device_id = "dev-studio-01".to_owned();
        self.connect_address = "198.51.100.14:47821".to_owned();
        self.connect_code = "FXTR-••••-0001".to_owned();
        self.sharing_active = true;
        self.service_status = ServiceStatus::Running;
        self.soft_kvm_enabled = true;
        self.approval.open = false;

        let mut sess = SessionTab::new(1, "Studio Mac", "198.51.100.14:47821");
        sess.synthetic_backdrop = true;
        self.sessions = vec![sess];

        match scene {
            "home" | "devices" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::DeviceDetail;
            }
            "connect" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::Connect;
            }
            "share" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::Share;
            }
            "kvm-sidecar" | "kvm" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::KvmSidecar;
                self.sidecar_active = true;
                self.soft_kvm_enabled = true;
            }
            "approval" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::Share;
                self.approval = ApprovalModalState {
                    open: true,
                    request_id: "req-fixture-01".to_owned(),
                    requester: "Maya Lin (MacBook Pro)".to_owned(),
                    source_ip: "203.0.113.45".to_owned(),
                    view_only_requested: false,
                    remaining_secs: 22,
                    total_secs: 30,
                };
            }
            "session" | "session-menu" => {
                self.active_tab_id = 1;
                if let Some(s) = self.sessions.first_mut() {
                    s.control_center_open = scene == "session-menu";
                    s.stats_hud_pinned = true;
                    s.transfer = TransferToast {
                        active: scene == "session",
                        file_name: "design-assets-v04.zip".to_owned(),
                        progress: 0.68,
                        detail: "142 MB / 208 MB · 48.2 MB/s · LZ4".to_owned(),
                    };
                }
            }
            "session-replay" | "replay" => {
                self.active_tab_id = 1;
                if let Some(s) = self.sessions.first_mut() {
                    s.stats_hud_pinned = true;
                    s.replay.active = true;
                    s.replay.playing = false;
                }
            }
            "session-coherence" | "coherence" => {
                self.active_tab_id = 1;
                if let Some(s) = self.sessions.first_mut() {
                    s.coherence_enabled = true;
                    s.coherence_windows = vec![
                        CoherenceWindowItem {
                            window_id: 101,
                            title: "video_layer.rs — remoters".to_owned(),
                            app_name: "Code".to_owned(),
                            bounds: CoherenceRect {
                                x: 120,
                                y: 88,
                                width: 1280,
                                height: 820,
                            },
                            is_popup: false,
                            is_focused: true,
                        },
                        CoherenceWindowItem {
                            window_id: 102,
                            title: "cargo test --workspace".to_owned(),
                            app_name: "Terminal".to_owned(),
                            bounds: CoherenceRect {
                                x: 1440,
                                y: 140,
                                width: 960,
                                height: 640,
                            },
                            is_popup: false,
                            is_focused: false,
                        },
                        CoherenceWindowItem {
                            window_id: 103,
                            title: "System Monitor".to_owned(),
                            app_name: "Activity".to_owned(),
                            bounds: CoherenceRect {
                                x: 320,
                                y: 740,
                                width: 780,
                                height: 460,
                            },
                            is_popup: false,
                            is_focused: false,
                        },
                    ];
                }
            }
            _ => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::DeviceDetail;
            }
        }
    }

    pub fn toggle_theme(&mut self) {
        let dark = matches!(self.theme_mode, ThemeMode::Dark)
            || (matches!(self.theme_mode, ThemeMode::System) && self.system_is_dark);
        self.theme_mode = if dark {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
    }

    pub fn toggle_locale(&mut self) {
        self.locale = if self.locale == LocaleId::ZhCn {
            LocaleId::En
        } else {
            LocaleId::ZhCn
        };
    }

    pub fn handle_action(&mut self, action_id: &str) -> bool {
        match action_id {
            "theme-toggle" => {
                self.toggle_theme();
                true
            }
            "locale-toggle" => {
                self.toggle_locale();
                true
            }
            "tab-home" => {
                self.active_tab_id = 0;
                true
            }
            "nav-connect" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::Connect;
                true
            }
            "nav-share" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::Share;
                true
            }
            "nav-kvm-sidecar" => {
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::KvmSidecar;
                true
            }
            "connect-now" => {
                if self.sessions.is_empty() {
                    let (title, addr) = self
                        .selected_device()
                        .map(|d| (d.name.clone(), d.address.clone()))
                        .unwrap_or_else(|| {
                            ("Remote Session".to_owned(), self.connect_address.clone())
                        });
                    let mut tab = SessionTab::new(1, title, addr);
                    tab.synthetic_backdrop = self.active_fixture.is_some();
                    self.sessions.push(tab);
                }
                self.active_tab_id = self.sessions[0].id;
                true
            }
            "share-toggle" => {
                self.sharing_active = !self.sharing_active;
                true
            }
            "sidecar-toggle" => {
                self.sidecar_active = !self.sidecar_active;
                true
            }
            "kvm-toggle" => {
                self.soft_kvm_enabled = !self.soft_kvm_enabled;
                true
            }
            "approval-deny" | "approval-view" | "approval-control" => {
                self.approval.open = false;
                true
            }
            _ if action_id.starts_with("tab-session:") => {
                if let Ok(id) = action_id["tab-session:".len()..].parse::<u64>() {
                    self.active_tab_id = id;
                    return true;
                }
                false
            }
            _ if action_id.starts_with("tab-close:") => {
                if let Ok(id) = action_id["tab-close:".len()..].parse::<u64>() {
                    self.sessions.retain(|t| t.id != id);
                    if self.active_tab_id == id {
                        self.active_tab_id = self.sessions.last().map(|t| t.id).unwrap_or(0);
                    }
                    return true;
                }
                false
            }
            _ if action_id.starts_with("device:") => {
                self.selected_device_id = action_id["device:".len()..].to_owned();
                self.active_tab_id = 0;
                self.home_workspace = HomeWorkspace::DeviceDetail;
                true
            }
            _ => {
                let close_id = if action_id == "session-disconnect" {
                    self.active_session().map(|s| s.id)
                } else {
                    None
                };
                if let Some(id) = close_id {
                    return self.handle_action(&format!("tab-close:{id}"));
                }
                if let Some(sess) = self.active_session_mut() {
                    match action_id {
                        "session-menu-toggle" => {
                            sess.control_center_open = !sess.control_center_open;
                            true
                        }
                        "session-audio-toggle" => {
                            sess.audio_muted = !sess.audio_muted;
                            true
                        }
                        "session-mic-toggle" => {
                            sess.mic_enabled = !sess.mic_enabled;
                            true
                        }
                        "session-privacy-toggle" => {
                            sess.privacy_screen = !sess.privacy_screen;
                            true
                        }
                        "session-static-rgb-toggle" => {
                            sess.static_rgb_enabled = !sess.static_rgb_enabled;
                            true
                        }
                        "session-coherence-toggle" => {
                            sess.coherence_enabled = !sess.coherence_enabled;
                            true
                        }
                        "session-stats-toggle" => {
                            sess.stats_hud_pinned = !sess.stats_hud_pinned;
                            true
                        }
                        "session-replay-toggle" => {
                            sess.replay.active = !sess.replay.active;
                            true
                        }
                        "replay-play-pause" => {
                            sess.replay.playing = !sess.replay.playing;
                            true
                        }
                        "replay-live" => {
                            sess.replay.active = false;
                            true
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_use_rfc5737_and_masked_codes_and_actions_work() {
        let mut st = AppState::default();
        st.apply_fixture("home");
        assert_eq!(st.active_tab_id, 0);
        assert_eq!(st.my_devices.len(), 3);
        assert!(st.my_devices[0].address.starts_with("198.51.100."));
        assert!(st.my_devices[0].masked_code.contains("••••"));

        assert!(st.handle_action("theme-toggle"));
        assert!(st.handle_action("locale-toggle"));
        assert_eq!(st.locale, LocaleId::ZhCn);

        st.apply_fixture("session-menu");
        assert!(st.active_session().unwrap().control_center_open);
        assert!(st.handle_action("session-mic-toggle"));
        assert!(st.active_session().unwrap().mic_enabled);

        st.apply_fixture("session-replay");
        assert!(st.active_session().unwrap().replay.active);
        assert!(st.handle_action("replay-live"));
        assert!(!st.active_session().unwrap().replay.active);

        st.apply_fixture("session-coherence");
        assert_eq!(st.active_session().unwrap().coherence_windows.len(), 3);

        st.apply_fixture("approval");
        assert!(st.approval.open);
        assert_eq!(st.approval.source_ip, "203.0.113.45");
        assert!(st.handle_action("approval-deny"));
        assert!(!st.approval.open);
    }
}
