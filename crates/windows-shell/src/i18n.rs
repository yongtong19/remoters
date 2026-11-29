use crate::cli::LocaleId;

pub struct Strings {
    pub app_name: &'static str,
    pub home_tab: &'static str,
    pub new_session: &'static str,
    pub lang_short: &'static str,
    pub switch_to_dark: &'static str,
    pub switch_to_light: &'static str,

    // Sidebar
    pub my_devices: &'static str,
    pub nearby_devices: &'static str,
    pub no_nearby_devices: &'static str,
    pub remote_section: &'static str,
    pub nav_connect: &'static str,
    pub nav_share: &'static str,
    pub nav_kvm_sidecar: &'static str,
    pub account: &'static str,
    pub sign_in: &'static str,
    pub status_online: &'static str,
    pub status_offline: &'static str,
    pub status_sharing: &'static str,

    // Connect & Device detail
    pub title_connect_to_device: &'static str,
    pub host_address: &'static str,
    pub pairing_code: &'static str,
    pub pairing_code_placeholder: &'static str,
    pub stream_quality: &'static str,
    pub codec: &'static str,
    pub dynamic_range: &'static str,
    pub frame_rate: &'static str,
    pub frame_pacing: &'static str,
    pub connect_btn: &'static str,
    pub wake_btn: &'static str,
    pub copy_address: &'static str,
    pub opt_hdr: &'static str,
    pub low_latency: &'static str,

    // Share & Windows Service
    pub title_share_this_device: &'static str,
    pub service_managed_badge: &'static str,
    pub service_ready_hint: &'static str,
    pub start_sharing: &'static str,
    pub stop_sharing: &'static str,
    pub invitation: &'static str,
    pub windows_service_title: &'static str,
    pub service_running: &'static str,
    pub service_stopped: &'static str,
    pub service_not_installed: &'static str,

    // KVM & Sidecar
    pub sidecar_title: &'static str,
    pub sidecar_subtitle: &'static str,
    pub sidecar_extend_btn: &'static str,
    pub sidecar_active_badge: &'static str,
    pub sidecar_ready_badge: &'static str,
    pub kvm_title: &'static str,
    pub kvm_subtitle: &'static str,
    pub kvm_enable_btn: &'static str,
    pub edge_left: &'static str,
    pub edge_right: &'static str,
    pub edge_top: &'static str,
    pub edge_bottom: &'static str,

    // Session & Control Center
    pub audio_label: &'static str,
    pub mic_label: &'static str,
    pub privacy_label: &'static str,
    pub static_rgb_label: &'static str,
    pub coherence_label: &'static str,
    pub replay_label: &'static str,
    pub stats_label: &'static str,
    pub disconnect_label: &'static str,
    pub on_label: &'static str,
    pub off_label: &'static str,
    pub muted_label: &'static str,
    pub live_label: &'static str,

    // Replay DVR
    pub replay_badge: &'static str,
    pub replay_save_clip: &'static str,
    pub replay_return_live: &'static str,

    // Coherence
    pub coherence_bar_title: &'static str,
    pub coherence_apps_btn: &'static str,
    pub coherence_desktop_btn: &'static str,

    // Approval Modal
    pub approval_title: &'static str,
    pub approval_subtitle: &'static str,
    pub approval_requester: &'static str,
    pub approval_source_ip: &'static str,
    pub approval_access: &'static str,
    pub approval_deny: &'static str,
    pub approval_allow_view: &'static str,
    pub approval_allow_control: &'static str,

    // Transfer toast
    pub transfer_cancel: &'static str,

    // Tray
    pub tray_open: &'static str,
    pub tray_toggle_sharing: &'static str,
    pub tray_quit: &'static str,
}

const ENGLISH: Strings = Strings {
    app_name: "Remote.rs",
    home_tab: "Home",
    new_session: "New connection",
    lang_short: "EN",
    switch_to_dark: "Switch to dark mode",
    switch_to_light: "Switch to light mode",

    my_devices: "My devices",
    nearby_devices: "Nearby devices",
    no_nearby_devices: "No nearby devices found",
    remote_section: "Remote",
    nav_connect: "Connect",
    nav_share: "Share",
    nav_kvm_sidecar: "KVM & Sidecar",
    account: "Account",
    sign_in: "Sign in",
    status_online: "Online",
    status_offline: "Offline",
    status_sharing: "Sharing",

    title_connect_to_device: "Connect to a device",
    host_address: "Host address",
    pairing_code: "Pairing code",
    pairing_code_placeholder: "Paste the host's code",
    stream_quality: "Stream quality",
    codec: "Codec",
    dynamic_range: "Dynamic range",
    frame_rate: "Frame rate",
    frame_pacing: "Frame pacing",
    connect_btn: "Connect",
    wake_btn: "Wake on LAN",
    copy_address: "Copy address",
    opt_hdr: "HDR 10-bit",
    low_latency: "Low latency",

    title_share_this_device: "Share this device",
    service_managed_badge: "Service managed",
    service_ready_hint: "Background service keeps sharing active across lock and login screens.",
    start_sharing: "Start sharing",
    stop_sharing: "Stop sharing",
    invitation: "Invitation",
    windows_service_title: "Windows Background Service",
    service_running: "Running",
    service_stopped: "Stopped",
    service_not_installed: "Not installed",

    sidecar_title: "Cross-Platform Sidecar",
    sidecar_subtitle: "Extend a remote Mac or Windows desktop onto this display as a virtual monitor.",
    sidecar_extend_btn: "Extend Display",
    sidecar_active_badge: "Active",
    sidecar_ready_badge: "Ready",
    kvm_title: "Soft KVM Edge Switching",
    kvm_subtitle: "Glide your mouse and keyboard seamlessly across nearby devices with zero video.",
    kvm_enable_btn: "Enable Soft KVM",
    edge_left: "Left",
    edge_right: "Right",
    edge_top: "Top",
    edge_bottom: "Bottom",

    audio_label: "Remote audio",
    mic_label: "Microphone",
    privacy_label: "Privacy screen",
    static_rgb_label: "Static RGB 4:4:4",
    coherence_label: "Coherence Mode",
    replay_label: "Instant Replay",
    stats_label: "Performance HUD",
    disconnect_label: "Disconnect",
    on_label: "On",
    off_label: "Off",
    muted_label: "Muted",
    live_label: "Live",

    replay_badge: "REPLAY",
    replay_save_clip: "Save clip",
    replay_return_live: "Live",

    coherence_bar_title: "Coherence Mode",
    coherence_apps_btn: "Remote Apps",
    coherence_desktop_btn: "Show Desktop",

    approval_title: "Incoming remote connection",
    approval_subtitle: "A remote viewer wants to connect to this device.",
    approval_requester: "Requester",
    approval_source_ip: "Source address",
    approval_access: "Requested access",
    approval_deny: "Deny",
    approval_allow_view: "View only",
    approval_allow_control: "Allow control",

    transfer_cancel: "Cancel",

    tray_open: "Open Remote.rs",
    tray_toggle_sharing: "Start / Stop Sharing",
    tray_quit: "Quit Remote.rs",
};

const ZH_CN: Strings = Strings {
    app_name: "Remote.rs",
    home_tab: "主页",
    new_session: "新建连接",
    lang_short: "中文",
    switch_to_dark: "切换到深色模式",
    switch_to_light: "切换到浅色模式",

    my_devices: "我的设备",
    nearby_devices: "附近设备",
    no_nearby_devices: "未发现附近设备",
    remote_section: "远程",
    nav_connect: "连接",
    nav_share: "共享",
    nav_kvm_sidecar: "KVM 与副屏",
    account: "账号",
    sign_in: "登录",
    status_online: "在线",
    status_offline: "离线",
    status_sharing: "共享中",

    title_connect_to_device: "连接到设备",
    host_address: "主机地址",
    pairing_code: "配对码",
    pairing_code_placeholder: "粘贴主机配对码",
    stream_quality: "串流画质",
    codec: "编码器",
    dynamic_range: "动态范围",
    frame_rate: "帧率",
    frame_pacing: "帧同步",
    connect_btn: "连接",
    wake_btn: "网络唤醒",
    copy_address: "复制地址",
    opt_hdr: "HDR 10-bit",
    low_latency: "低延迟",

    title_share_this_device: "共享此设备",
    service_managed_badge: "服务托管中",
    service_ready_hint: "后台服务可在锁屏与登录界面期间保持远程共享在线。",
    start_sharing: "开始共享",
    stop_sharing: "停止共享",
    invitation: "共享邀请",
    windows_service_title: "Windows 后台服务",
    service_running: "运行中",
    service_stopped: "已停止",
    service_not_installed: "未安装",

    sidecar_title: "跨平台副屏 Sidecar",
    sidecar_subtitle: "将远程 Mac 或 Windows 桌面扩展到本机显示器，作为高清副屏使用。",
    sidecar_extend_btn: "扩展到此屏幕",
    sidecar_active_badge: "已激活",
    sidecar_ready_badge: "就绪",
    kvm_title: "软 KVM 边缘跨屏",
    kvm_subtitle: "鼠标移至屏幕边缘即可无延迟切换键鼠控制，零视频流开销。",
    kvm_enable_btn: "启用软 KVM",
    edge_left: "左侧",
    edge_right: "右侧",
    edge_top: "顶部",
    edge_bottom: "底部",

    audio_label: "远程音频",
    mic_label: "麦克风",
    privacy_label: "隐私屏保",
    static_rgb_label: "无损静态文字",
    coherence_label: "融合模式",
    replay_label: "即时回放 DVR",
    stats_label: "性能浮窗",
    disconnect_label: "断开连接",
    on_label: "开启",
    off_label: "关闭",
    muted_label: "已静音",
    live_label: "实时",

    replay_badge: "回放",
    replay_save_clip: "保存片段",
    replay_return_live: "返回实时",

    coherence_bar_title: "融合模式",
    coherence_apps_btn: "远程应用",
    coherence_desktop_btn: "显示桌面",

    approval_title: "远程连接请求",
    approval_subtitle: "有一台远程设备正在请求连接到本机。",
    approval_requester: "请求者",
    approval_source_ip: "来源地址",
    approval_access: "请求权限",
    approval_deny: "拒绝",
    approval_allow_view: "仅观看",
    approval_allow_control: "允许控制",

    transfer_cancel: "取消",

    tray_open: "打开 Remote.rs",
    tray_toggle_sharing: "开始 / 停止共享",
    tray_quit: "退出 Remote.rs",
};

pub const fn strings_for(locale: LocaleId) -> &'static Strings {
    match locale {
        LocaleId::ZhCn => &ZH_CN,
        _ => &ENGLISH,
    }
}

pub fn detect_system_locale() -> LocaleId {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buf = [0u16; 85];
        let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
        if len > 1 {
            let name = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
            if let Some(loc) = LocaleId::parse(&name) {
                return loc;
            }
        }
    }
    LocaleId::En
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn en_and_zh_cn_strings_match_parity() {
        assert_eq!(strings_for(LocaleId::En).home_tab, "Home");
        assert_eq!(strings_for(LocaleId::ZhCn).home_tab, "主页");
        assert_eq!(strings_for(LocaleId::En).lang_short, "EN");
        assert_eq!(strings_for(LocaleId::ZhCn).lang_short, "中文");
        assert_eq!(strings_for(LocaleId::ZhCn).coherence_label, "融合模式");
    }
}
