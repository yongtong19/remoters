import Foundation

public enum AppLocale: String, CaseIterable, Identifiable, Codable, Sendable {
    case en
    case zhCN = "zh-CN"

    public var id: String { rawValue }

    public var shortLabel: String {
        switch self {
        case .en: return "EN"
        case .zhCN: return "中文"
        }
    }

    public var nativeName: String {
        switch self {
        case .en: return "English"
        case .zhCN: return "简体中文"
        }
    }

    public static func parse(_ raw: String?) -> AppLocale {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
              !trimmed.isEmpty else {
            let preferred = Locale.preferredLanguages.first?.lowercased() ?? "en"
            return preferred.hasPrefix("zh") ? .zhCN : .en
        }
        if trimmed.hasPrefix("zh") {
            return .zhCN
        }
        return .en
    }
}

public struct L10nStrings: Sendable {
    // Top bar & multi-session tab bar
    public let appName: String
    public let lanVpnChip: String
    public let homeTab: String
    public let newSession: String
    public let closeTab: String
    public let language: String
    public let switchToDark: String
    public let switchToLight: String

    // Sidebar & workspace header
    public let myDevices: String
    public let refreshMyDevices: String
    public let signInToSync: String
    public let syncingDevices: String
    public let nearbyDevices: String
    public let scanNearbyDevices: String
    public let listeningOnLan: String
    public let remoteSection: String
    public let navConnect: String
    public let navShare: String
    public let navKvmSidecar: String
    public let navSettings: String
    public let account: String
    public let newAccount: String
    public let signIn: String
    public let signOut: String
    public let manageAccount: String
    public let refresh: String
    public let scan: String
    public let statusConnected: String
    public let statusOnline: String
    public let statusOffline: String
    public let statusSharing: String
    public let statusReady: String
    public let titleShareThisDevice: String
    public let titleConnectToDevice: String
    public let titleCreateAccount: String
    public let titleSignInRemoters: String
    public let titleSettings: String

    // Connect & quality
    public let hostAddress: String
    public let pairingCode: String
    public let pairingCodePlaceholder: String
    public let displayResolution: String
    public let displayResolutionHint: String
    public let advancedOptions: String
    public let streamQuality: String
    public let connectBtn: String
    public let viewOnly: String
    public let codec: String
    public let dynamicRange: String
    public let frameRate: String
    public let bitrate: String
    public let framePacing: String
    public let optAuto: String
    public let optSdr: String
    public let optHdr10Bit: String
    public let lowLatency: String
    public let balanced: String
    public let matchThisDisplay: String
    public let hostDefault: String
    public let enterDesktop: String
    public let refreshPreview: String
    public let copyAddress: String
    public let addressCopied: String
    public let pairingCodeCopied: String

    // Pairing QR
    public let pairingQrTitle: String
    public let pairingQrHint: String
    public let copyQr: String
    public let qrCopied: String
    public let pasteQr: String
    public let uploadQrImage: String
    public let qrDropHint: String
    public let qrFilledFeedback: String
    public let qrPasteEmptyError: String
    public let qrDecodeNotFoundError: String
    public let qrDecodeInvalidUriError: String
    public let qrDecodeInvalidImageError: String

    // Share & service
    public let localOrVpnIp: String
    public let port: String
    public let display: String
    public let virtualResolution: String
    public let virtualResolutionHint: String
    public let viewOnlyHint: String
    public let privacyScreen: String
    public let privacyScreenHint: String
    public let multiControlMode: String
    public let controlCollaborative: String
    public let controlSingle: String
    public let controlModeHint: String
    public let startSharing: String
    public let stopSharing: String
    public let invitation: String
    public let waitingForGuest: String
    public let discoverableOnLan: String
    public let copy: String
    public let show: String
    public let hide: String
    public let rotatePairingCode: String
    public let serviceTitle: String
    public let serviceHintMacos: String
    public let serviceRunning: String
    public let serviceInstalled: String
    public let serviceInstall: String
    public let serviceUpdate: String
    public let serviceUninstall: String
    public let serviceManagedBadge: String
    public let serviceReadyHint: String
    public let serviceApplySettings: String

    // Devices & Account
    public let createAccount: String
    public let authSubtitle: String
    public let serverUrl: String
    public let username: String
    public let displayName: String
    public let password: String
    public let inviteCode: String
    public let inviteCodePlaceholder: String
    public let totpCode: String
    public let totpPlaceholder: String
    public let sharedBadge: String
    public let sharedDevices: String
    public let sharedByPrefix: String
    public let thisDevice: String
    public let noDevicesSynced: String
    public let noNearbyDevices: String
    public let remove: String
    public let confirmRemove: String
    public let wakeOnLan: String
    public let wakeDevice: String
    public let wakingDevice: String

    // Session & Control Center
    public let waitingForRemoteDisplay: String
    public let sessionControlling: String
    public let sessionViewing: String
    public let sessionControls: String
    public let hideControlBar: String
    public let showControlBar: String
    public let switchSession: String
    public let switchDisplay: String
    public let displayVirtualBadge: String
    public let takeControl: String
    public let releaseInput: String
    public let stats: String
    public let liveStats: String
    public let stream: String
    public let qualityAndDisplay: String
    public let cursorMode: String
    public let cursorModeLocal: String
    public let cursorModeHost: String
    public let resolution: String
    public let maxFps: String
    public let pinStatsOverlay: String
    public let hideStatsOverlay: String
    public let network: String
    public let e2eLatency: String
    public let encodeDecode: String
    public let queueJitter: String
    public let rttLoss: String
    public let frameDrops: String
    public let displayRefresh: String
    public let presentCadence: String
    public let hitchesLabel: String
    public let resetProbe: String
    public let copyDiagnosis: String
    public let diagnosisCopied: String
    public let menuSectionActions: String
    public let menuSectionSettings: String
    public let menuTileAudio: String
    public let menuTileMic: String
    public let menuTilePrivacy: String
    public let menuTileFullscreen: String
    public let staticFullColor: String
    public let disconnect: String
    public let cancel: String
    public let retryNow: String
    public let cancelTransfer: String
    public let sendAnyway: String

    // Instant Replay & Rewind
    public let instantReplay: String
    public let replaySaveClip: String
    public let replayInstantRewind: String
    public let replayBuffer: String
    public let replayOff: String
    public let replayBadge: String
    public let replayLive: String
    public let replayActive: String
    public let replayShowInFolder: String
    public let replayPlay: String
    public let replayPause: String

    // Coherence Mode
    public let coherenceMode: String
    public let coherenceOn: String
    public let coherenceFullDesktop: String
    public let coherenceApps: String
    public let coherenceRemoteApps: String
    public let coherenceNoWindows: String
    public let coherenceNoWindowsHint: String
    public let coherenceFocus: String
    public let coherenceRestore: String

    // Sidecar & Soft KVM
    public let kvmSidecarTitle: String
    public let kvmSidecarSubtitle: String
    public let sidecarSectionTitle: String
    public let sidecarTargetDevice: String
    public let sidecarNoTargetDevices: String
    public let sidecarPlacement: String
    public let sidecarResolutionScale: String
    public let sidecarExtendBtn: String
    public let sidecarQuickBtn: String
    public let sidecarTeardownHint: String
    public let sidecarStatusReady: String
    public let sidecarStatusRequesting: String
    public let sidecarStatusActive: String
    public let edgeLeft: String
    public let edgeRight: String
    public let edgeTop: String
    public let edgeBottom: String
    public let kvmSectionTitle: String
    public let kvmZeroVideoBadge: String
    public let kvmEnableToggle: String
    public let kvmThisComputer: String
    public let kvmLocalBadge: String
    public let kvmAssignSlot: String
    public let kvmClearSlot: String
    public let kvmEdgeLockMac: String
    public let kvmEdgeLockHint: String
    public let kvmFullscreenGuard: String
    public let kvmFullscreenGuardHint: String
    public let kvmStatusOn: String
    public let kvmStatusOff: String

    // Host approval modal
    public let approvalTitle: String
    public let approvalSubtitle: String
    public let approvalRequesterLabel: String
    public let approvalGuestLabel: String
    public let approvalSourceIpLabel: String
    public let approvalAccessLabel: String
    public let approvalAccessControl: String
    public let approvalAccessViewOnly: String
    public let approvalAllowControl: String
    public let approvalAllowViewOnly: String
    public let approvalDeny: String
    public let approvalTimeoutHint: String

    // Updates & Settings
    public let checkForUpdates: String
    public let updateAvailable: String
    public let updateDownloadInstall: String
    public let updateDownloading: String
    public let updateSha256Verified: String
    public let updateOpenInstaller: String
    public let updateReleasesLink: String
    public let settingsAppearance: String
    public let settingsSystem: String
    public let settingsLight: String
    public let settingsDark: String
    public let settingsInputTitle: String
    public let settingsCmdCtrlRemap: String
    public let settingsCmdCtrlRemapHint: String
    public let settingsColorTitle: String
    public let settingsXdrColorHint: String

    // Formatters
    public func fmtSaveReplay(_ secs: Int) -> String {
        isChinese ? "保存最近 \(secs) 秒片段" : "Save last \(secs)s clip"
    }

    public func fmtApprovalCountdown(_ secs: Int) -> String {
        isChinese ? "\(secs) 秒" : "\(secs)s"
    }

    public func fmtReconnecting(_ attempt: Int, _ maxAttempts: Int) -> String {
        isChinese ? "正在重连 (\(attempt)/\(maxAttempts))…" : "Reconnecting (\(attempt)/\(maxAttempts))…"
    }

    public func fmtClipboardExceedsLimit(_ count: Int, _ size: String) -> String {
        isChinese ? "剪贴板中的 \(count) 个文件（\(size)）超出自动同步上限" : "\(count) clipboard files (\(size)) exceed auto-sync limit"
    }

    public func fmtReplaySaved(_ secs: Int, _ size: String) -> String {
        isChinese ? "已保存 \(secs) 秒回放（\(size)）" : "Saved \(secs)s replay (\(size))"
    }

    public func fmtWolSent(_ mac: String) -> String {
        isChinese ? "已向 \(mac) 发送唤醒魔术包。" : "Wake-on-LAN magic packet sent to \(mac)."
    }

    public func fmtGamepads(_ count: Int) -> String {
        isChinese ? "\(count) 手柄" : "\(count) pad"
    }

    public let isChinese: Bool

    public static func forLocale(_ locale: AppLocale) -> L10nStrings {
        switch locale {
        case .en: return .en
        case .zhCN: return .zhCN
        }
    }

    public static let en = L10nStrings(
        appName: "Remote.rs",
        lanVpnChip: "LAN · VPN",
        homeTab: "Home",
        newSession: "New connection",
        closeTab: "Close tab",
        language: "Language",
        switchToDark: "Switch to dark mode",
        switchToLight: "Switch to light mode",
        myDevices: "My devices",
        refreshMyDevices: "Refresh My devices",
        signInToSync: "Sign in to sync",
        syncingDevices: "Syncing devices…",
        nearbyDevices: "Nearby devices",
        scanNearbyDevices: "Scan nearby devices",
        listeningOnLan: "Listening on LAN…",
        remoteSection: "Remote",
        navConnect: "Connect",
        navShare: "Share",
        navKvmSidecar: "Sidecar & KVM",
        navSettings: "Settings",
        account: "Account",
        newAccount: "New account",
        signIn: "Sign in",
        signOut: "Sign out",
        manageAccount: "Manage",
        refresh: "Refresh",
        scan: "Scan",
        statusConnected: "Connected",
        statusOnline: "Online",
        statusOffline: "Offline",
        statusSharing: "Sharing",
        statusReady: "Ready",
        titleShareThisDevice: "Share this device",
        titleConnectToDevice: "Connect to a device",
        titleCreateAccount: "Create your Remote.rs account",
        titleSignInRemoters: "Sign in to Remote.rs",
        titleSettings: "Settings",
        hostAddress: "Host address",
        pairingCode: "Pairing code",
        pairingCodePlaceholder: "Paste the host’s code",
        displayResolution: "Display resolution",
        displayResolutionHint: "Applied when the host uses an adaptive virtual display.",
        advancedOptions: "Advanced options",
        streamQuality: "Stream quality",
        connectBtn: "Connect",
        viewOnly: "View only",
        codec: "Codec",
        dynamicRange: "Dynamic range",
        frameRate: "Frame rate",
        bitrate: "Bitrate",
        framePacing: "Frame pacing",
        optAuto: "Auto",
        optSdr: "SDR",
        optHdr10Bit: "HDR 10-bit",
        lowLatency: "Low latency",
        balanced: "Balanced",
        matchThisDisplay: "Match this display",
        hostDefault: "Host default",
        enterDesktop: "Enter desktop",
        refreshPreview: "Refresh preview",
        copyAddress: "Copy address",
        addressCopied: "Address copied.",
        pairingCodeCopied: "Pairing code copied.",
        pairingQrTitle: "Pairing QR Code",
        pairingQrHint: "Scan or copy this QR code to fill the host address and pairing code.",
        copyQr: "Copy QR",
        qrCopied: "Pairing QR code copied.",
        pasteQr: "Paste QR",
        uploadQrImage: "Upload QR Image",
        qrDropHint: "Drop a pairing QR image here, or paste / upload to auto-fill connection details.",
        qrFilledFeedback: "Connection details filled from QR code. Review and click Connect.",
        qrPasteEmptyError: "No QR image or remoters:// pairing link found in clipboard.",
        qrDecodeNotFoundError: "No QR code was detected in that image.",
        qrDecodeInvalidUriError: "QR code is not a valid Remote.rs pairing link.",
        qrDecodeInvalidImageError: "Could not read that image.",
        localOrVpnIp: "Local or VPN IPv4 address",
        port: "Port",
        display: "Display",
        virtualResolution: "Virtual resolution",
        virtualResolutionHint: "Adapts to the guest’s display resolution automatically when set to adaptive.",
        viewOnlyHint: "View-only guests can see your screen.",
        privacyScreen: "Privacy screen",
        privacyScreenHint: "Blank physical displays on this device while a remote viewer is connected.",
        multiControlMode: "Multi-device control",
        controlCollaborative: "Simultaneous",
        controlSingle: "Single controller",
        controlModeHint: "Allow all connected viewers to control together, or restrict control to the first viewer.",
        startSharing: "Start sharing",
        stopSharing: "Stop sharing",
        invitation: "Invitation",
        waitingForGuest: "Waiting for guest",
        discoverableOnLan: "Discoverable on LAN",
        copy: "Copy",
        show: "Show",
        hide: "Hide",
        rotatePairingCode: "Rotate code",
        serviceTitle: "Unattended Background Service",
        serviceHintMacos: "Runs across lock screen, login screen, and clamshell mode using Touch ID / admin authorization.",
        serviceRunning: "Running",
        serviceInstalled: "Installed",
        serviceInstall: "Install System Service",
        serviceUpdate: "Update Service Config",
        serviceUninstall: "Uninstall",
        serviceManagedBadge: "Managed by background service",
        serviceReadyHint: "Background service is running. Closing this window keeps remote access active.",
        serviceApplySettings: "Apply settings",
        createAccount: "Create account",
        authSubtitle: "Sync your Macs and Windows PCs for one-click remote access.",
        serverUrl: "Server URL",
        username: "Username",
        displayName: "Display name",
        password: "Password",
        inviteCode: "Invite code",
        inviteCodePlaceholder: "Optional unless invite-only",
        totpCode: "Verification code (2FA)",
        totpPlaceholder: "6-digit code",
        sharedBadge: "Shared",
        sharedDevices: "Shared with me",
        sharedByPrefix: "Shared by",
        thisDevice: "This device",
        noDevicesSynced: "No devices yet",
        noNearbyDevices: "No nearby devices",
        remove: "Remove",
        confirmRemove: "Confirm remove",
        wakeOnLan: "Wake-on-LAN",
        wakeDevice: "Wake device",
        wakingDevice: "Waking…",
        waitingForRemoteDisplay: "Waiting for the remote display…",
        sessionControlling: "Controlling",
        sessionViewing: "Viewing",
        sessionControls: "Session controls",
        hideControlBar: "Hide control bar",
        showControlBar: "Show control bar",
        switchSession: "Switch session",
        switchDisplay: "Switch display",
        displayVirtualBadge: "Virtual",
        takeControl: "Take control",
        releaseInput: "Release input",
        stats: "Stream statistics",
        liveStats: "Live stats",
        stream: "Stream",
        qualityAndDisplay: "Quality & display",
        cursorMode: "Cursor mode",
        cursorModeLocal: "Local",
        cursorModeHost: "Host native",
        resolution: "Resolution",
        maxFps: "Max FPS",
        pinStatsOverlay: "Pin stats overlay",
        hideStatsOverlay: "Hide stats overlay",
        network: "Network",
        e2eLatency: "E2E latency",
        encodeDecode: "Encode / Decode",
        queueJitter: "Queue / Jitter",
        rttLoss: "RTT / Loss",
        frameDrops: "Drops",
        displayRefresh: "Display Hz",
        presentCadence: "Present Δt",
        hitchesLabel: "Hitches",
        resetProbe: "Reset",
        copyDiagnosis: "Copy diagnosis",
        diagnosisCopied: "Copied",
        menuSectionActions: "Actions",
        menuSectionSettings: "Settings",
        menuTileAudio: "Sound",
        menuTileMic: "Mic",
        menuTilePrivacy: "Privacy",
        menuTileFullscreen: "Fullscreen",
        staticFullColor: "Static full-color",
        disconnect: "Disconnect",
        cancel: "Cancel",
        retryNow: "Retry now",
        cancelTransfer: "Cancel transfer",
        sendAnyway: "Send anyway",
        instantReplay: "Instant replay",
        replaySaveClip: "Save clip",
        replayInstantRewind: "Instant Rewind",
        replayBuffer: "Replay buffer",
        replayOff: "Off",
        replayBadge: "REPLAY",
        replayLive: "Live",
        replayActive: "Active",
        replayShowInFolder: "Show in folder",
        replayPlay: "Play",
        replayPause: "Pause",
        coherenceMode: "Coherence Mode",
        coherenceOn: "On",
        coherenceFullDesktop: "Full Desktop",
        coherenceApps: "Apps",
        coherenceRemoteApps: "Remote Apps",
        coherenceNoWindows: "No open remote windows yet",
        coherenceNoWindowsHint: "Launch an application from Apps below or open a window on the remote desktop.",
        coherenceFocus: "Focus",
        coherenceRestore: "Restore",
        kvmSidecarTitle: "Sidecar & KVM",
        kvmSidecarSubtitle: "Extend your desktop as a wireless monitor or glide your cursor seamlessly across nearby devices.",
        sidecarSectionTitle: "Wireless Display (Sidecar)",
        sidecarTargetDevice: "Target device",
        sidecarNoTargetDevices: "No online sharing devices available. Start sharing on another device or sign in.",
        sidecarPlacement: "Display placement",
        sidecarResolutionScale: "Resolution & scale",
        sidecarExtendBtn: "Extend as Wireless Display",
        sidecarQuickBtn: "Wireless Display",
        sidecarTeardownHint: "The virtual display is removed automatically when the session closes.",
        sidecarStatusReady: "Ready",
        sidecarStatusRequesting: "Creating display…",
        sidecarStatusActive: "Extended",
        edgeLeft: "Left",
        edgeRight: "Right",
        edgeTop: "Top",
        edgeBottom: "Bottom",
        kvmSectionTitle: "Soft KVM (Screen-Edge Topology)",
        kvmZeroVideoBadge: "Zero-video · Input & clipboard",
        kvmEnableToggle: "Enable Soft KVM",
        kvmThisComputer: "This Computer",
        kvmLocalBadge: "Local",
        kvmAssignSlot: "Assign device",
        kvmClearSlot: "Clear",
        kvmEdgeLockMac: "Edge lock (⌘⇧L)",
        kvmEdgeLockHint: "Temporarily keep the cursor confined to this screen.",
        kvmFullscreenGuard: "Pause in fullscreen apps",
        kvmFullscreenGuardHint: "Suspend screen-edge crossing while a fullscreen game or app is focused.",
        kvmStatusOn: "On",
        kvmStatusOff: "Off",
        approvalTitle: "Connection request",
        approvalSubtitle: "Review who is requesting access to your screen.",
        approvalRequesterLabel: "Requester",
        approvalGuestLabel: "Guest",
        approvalSourceIpLabel: "Source IP",
        approvalAccessLabel: "Requested access",
        approvalAccessControl: "Full control",
        approvalAccessViewOnly: "View only",
        approvalAllowControl: "Allow control",
        approvalAllowViewOnly: "Allow view only",
        approvalDeny: "Deny",
        approvalTimeoutHint: "Declining or letting the timer expire denies the connection automatically.",
        checkForUpdates: "Check for updates",
        updateAvailable: "Update available",
        updateDownloadInstall: "Download & Install",
        updateDownloading: "Downloading…",
        updateSha256Verified: "SHA-256 verified",
        updateOpenInstaller: "Open installer",
        updateReleasesLink: "Releases",
        settingsAppearance: "Appearance",
        settingsSystem: "System",
        settingsLight: "Light",
        settingsDark: "Dark",
        settingsInputTitle: "Keyboard & Input",
        settingsCmdCtrlRemap: "Swap Command and Control for Windows / Linux hosts",
        settingsCmdCtrlRemapHint: "Maps ⌘C/⌘V/⌘A to Ctrl shortcuts on non-macOS peers while preserving local hotkeys.",
        settingsColorTitle: "Display & Color Pipeline",
        settingsXdrColorHint: "Zero-copy AVSampleBufferDisplayLayer tags 8-bit SDR as sRGB (1-13-1) and preserves 10-bit PQ HDR on Mini-LED XDR displays.",
        isChinese: false
    )

    public static let zhCN = L10nStrings(
        appName: "Remote.rs",
        lanVpnChip: "局域网 · VPN",
        homeTab: "主页",
        newSession: "新建连接",
        closeTab: "关闭标签页",
        language: "语言",
        switchToDark: "切换到深色模式",
        switchToLight: "切换到浅色模式",
        myDevices: "我的设备",
        refreshMyDevices: "刷新我的设备",
        signInToSync: "登录以同步设备",
        syncingDevices: "正在同步设备…",
        nearbyDevices: "附近设备",
        scanNearbyDevices: "扫描附近设备",
        listeningOnLan: "正在监听局域网…",
        remoteSection: "远程",
        navConnect: "连接",
        navShare: "共享",
        navKvmSidecar: "副屏与 KVM",
        navSettings: "设置",
        account: "账号",
        newAccount: "新账号",
        signIn: "登录",
        signOut: "退出登录",
        manageAccount: "管理",
        refresh: "刷新",
        scan: "扫描",
        statusConnected: "已连接",
        statusOnline: "在线",
        statusOffline: "离线",
        statusSharing: "共享中",
        statusReady: "就绪",
        titleShareThisDevice: "共享此设备",
        titleConnectToDevice: "连接到设备",
        titleCreateAccount: "创建你的 Remote.rs 账号",
        titleSignInRemoters: "登录 Remote.rs",
        titleSettings: "设置",
        hostAddress: "主机地址",
        pairingCode: "配对码",
        pairingCodePlaceholder: "粘贴主机配对码",
        displayResolution: "显示分辨率",
        displayResolutionHint: "当主机使用自适应虚拟显示器时生效。",
        advancedOptions: "高级选项",
        streamQuality: "串流画质",
        connectBtn: "连接",
        viewOnly: "仅观看",
        codec: "编码器",
        dynamicRange: "动态范围",
        frameRate: "帧率",
        bitrate: "码率",
        framePacing: "帧同步",
        optAuto: "自动",
        optSdr: "SDR",
        optHdr10Bit: "HDR 10-bit",
        lowLatency: "低延迟",
        balanced: "平滑",
        matchThisDisplay: "匹配本机显示器",
        hostDefault: "主机默认",
        enterDesktop: "进入桌面",
        refreshPreview: "刷新预览",
        copyAddress: "复制地址",
        addressCopied: "已复制地址。",
        pairingCodeCopied: "已复制配对码。",
        pairingQrTitle: "配对二维码",
        pairingQrHint: "扫码或复制此二维码图片，可自动填入主机地址和配对码。",
        copyQr: "复制二维码",
        qrCopied: "已复制配对二维码。",
        pasteQr: "粘贴二维码",
        uploadQrImage: "上传二维码图片",
        qrDropHint: "将配对二维码图片拖放到此处，或粘贴/上传以自动填入连接信息。",
        qrFilledFeedback: "已从二维码填入连接信息，请核对后点击连接。",
        qrPasteEmptyError: "剪贴板中未找到二维码图片或 remoters:// 配对链接。",
        qrDecodeNotFoundError: "未能从该图片中识别出二维码。",
        qrDecodeInvalidUriError: "该二维码不是有效的 Remote.rs 配对链接。",
        qrDecodeInvalidImageError: "无法读取该图片。",
        localOrVpnIp: "本地或 VPN IPv4 地址",
        port: "端口",
        display: "显示器",
        virtualResolution: "虚拟分辨率",
        virtualResolutionHint: "设为自适应时将自动匹配来宾的显示分辨率。",
        viewOnlyHint: "仅观看模式下，来宾只能查看你的屏幕。",
        privacyScreen: "隐私屏保",
        privacyScreenHint: "远程来宾连接期间自动黑屏保护本机物理显示器，断开后立即恢复。",
        multiControlMode: "多设备控制",
        controlCollaborative: "同时操作",
        controlSingle: "单主控",
        controlModeHint: "允许所有已连接设备同时控制，或仅允许首个连接设备控制（其余仅观看）。",
        startSharing: "开始共享",
        stopSharing: "停止共享",
        invitation: "共享邀请",
        waitingForGuest: "等待来宾连接",
        discoverableOnLan: "局域网可发现",
        copy: "复制",
        show: "显示",
        hide: "隐藏",
        rotatePairingCode: "刷新配对码",
        serviceTitle: "系统后台服务（无人值守）",
        serviceHintMacos: "通过触控 ID 或管理员授权安装，支持锁屏、登录界面及合盖无显示器下自动保持共享。",
        serviceRunning: "运行中",
        serviceInstalled: "已安装",
        serviceInstall: "安装系统服务",
        serviceUpdate: "更新服务配置",
        serviceUninstall: "卸载服务",
        serviceManagedBadge: "由后台服务托管",
        serviceReadyHint: "后台服务正在运行。关闭此窗口不会中断远程访问。",
        serviceApplySettings: "应用设置",
        createAccount: "创建账号",
        authSubtitle: "同步你的 Mac 与 Windows 电脑，一键远程访问。",
        serverUrl: "服务器地址",
        username: "用户名",
        displayName: "显示名称",
        password: "密码",
        inviteCode: "邀请码",
        inviteCodePlaceholder: "选填（仅邀注册模式必填）",
        totpCode: "两步验证码 (2FA)",
        totpPlaceholder: "6 位验证码",
        sharedBadge: "共享",
        sharedDevices: "共享给我的设备",
        sharedByPrefix: "共享者",
        thisDevice: "本机",
        noDevicesSynced: "暂无同步设备",
        noNearbyDevices: "未发现附近设备",
        remove: "移除",
        confirmRemove: "确认移除",
        wakeOnLan: "网络唤醒 (WoL)",
        wakeDevice: "唤醒设备",
        wakingDevice: "正在唤醒…",
        waitingForRemoteDisplay: "正在等待远程画面…",
        sessionControlling: "控制中",
        sessionViewing: "观看中",
        sessionControls: "会话控制",
        hideControlBar: "隐藏控制中心",
        showControlBar: "显示控制中心",
        switchSession: "切换会话",
        switchDisplay: "切换显示器",
        displayVirtualBadge: "虚拟",
        takeControl: "接管控制",
        releaseInput: "释放输入",
        stats: "串流统计",
        liveStats: "实时统计",
        stream: "当前流",
        qualityAndDisplay: "画质与显示",
        cursorMode: "光标模式",
        cursorModeLocal: "本地",
        cursorModeHost: "远程原生",
        resolution: "分辨率",
        maxFps: "最大帧率",
        pinStatsOverlay: "固定性能浮窗",
        hideStatsOverlay: "隐藏性能浮窗",
        network: "网络",
        e2eLatency: "端到端延迟",
        encodeDecode: "编码 / 解码",
        queueJitter: "队列 / 抖动",
        rttLoss: "RTT / 丢包",
        frameDrops: "丢帧",
        displayRefresh: "屏幕刷新",
        presentCadence: "呈现间隔",
        hitchesLabel: "卡顿 / 跳帧",
        resetProbe: "重置",
        copyDiagnosis: "复制诊断",
        diagnosisCopied: "已复制",
        menuSectionActions: "功能",
        menuSectionSettings: "设置",
        menuTileAudio: "声音",
        menuTileMic: "麦克风",
        menuTilePrivacy: "隐私",
        menuTileFullscreen: "全屏",
        staticFullColor: "静态全彩",
        disconnect: "断开连接",
        cancel: "取消",
        retryNow: "立即重试",
        cancelTransfer: "取消传输",
        sendAnyway: "仍然发送",
        instantReplay: "即时回放",
        replaySaveClip: "保存片段",
        replayInstantRewind: "即时回看",
        replayBuffer: "回放缓冲",
        replayOff: "关闭",
        replayBadge: "回放",
        replayLive: "实时",
        replayActive: "回看中",
        replayShowInFolder: "在文件夹中显示",
        replayPlay: "播放",
        replayPause: "暂停",
        coherenceMode: "融合模式",
        coherenceOn: "已开启",
        coherenceFullDesktop: "完整桌面",
        coherenceApps: "应用",
        coherenceRemoteApps: "远程应用",
        coherenceNoWindows: "暂无打开的远程窗口",
        coherenceNoWindowsHint: "请点击下方“应用”启动远程程序，或在远程桌面上打开窗口。",
        coherenceFocus: "前置",
        coherenceRestore: "还原",
        kvmSidecarTitle: "无线副屏与软 KVM",
        kvmSidecarSubtitle: "将本机作为无线扩展副屏使用，或将鼠标键盘无缝滑跨至相邻设备。",
        sidecarSectionTitle: "无线扩展副屏 (Sidecar)",
        sidecarTargetDevice: "目标设备",
        sidecarNoTargetDevices: "暂无在线共享设备。请在另一台设备上开启共享或登录账号。",
        sidecarPlacement: "副屏方位",
        sidecarResolutionScale: "分辨率与缩放",
        sidecarExtendBtn: "作为无线副屏扩展",
        sidecarQuickBtn: "无线副屏",
        sidecarTeardownHint: "断开副屏会话后将自动卸载虚拟显示器，不残留幽灵屏幕。",
        sidecarStatusReady: "就绪",
        sidecarStatusRequesting: "正在创建虚拟屏…",
        sidecarStatusActive: "已扩展",
        edgeLeft: "左侧",
        edgeRight: "右侧",
        edgeTop: "上方",
        edgeBottom: "下方",
        kvmSectionTitle: "软 KVM（屏幕边缘拓扑）",
        kvmZeroVideoBadge: "零视频流 · 键鼠与剪贴板",
        kvmEnableToggle: "启用软 KVM",
        kvmThisComputer: "本机",
        kvmLocalBadge: "本地",
        kvmAssignSlot: "绑定设备",
        kvmClearSlot: "清除",
        kvmEdgeLockMac: "锁定屏幕边缘 (⌘⇧L)",
        kvmEdgeLockHint: "开启后暂时将指针限制在当前屏幕上。",
        kvmFullscreenGuard: "全屏应用时暂停",
        kvmFullscreenGuardHint: "当全屏游戏或视频处于前台时暂停边缘穿越。",
        kvmStatusOn: "已开启",
        kvmStatusOff: "已关闭",
        approvalTitle: "远程连接请求",
        approvalSubtitle: "请在允许访问屏幕前确认请求者信息。",
        approvalRequesterLabel: "请求者",
        approvalGuestLabel: "访客",
        approvalSourceIpLabel: "来源 IP",
        approvalAccessLabel: "请求权限",
        approvalAccessControl: "完全控制",
        approvalAccessViewOnly: "仅观看",
        approvalAllowControl: "允许控制",
        approvalAllowViewOnly: "仅允许观看",
        approvalDeny: "拒绝",
        approvalTimeoutHint: "拒绝或倒计时结束后将自动拒绝本次连接请求。",
        checkForUpdates: "检查更新",
        updateAvailable: "发现新版本",
        updateDownloadInstall: "下载并安装",
        updateDownloading: "正在下载…",
        updateSha256Verified: "SHA-256 校验通过",
        updateOpenInstaller: "打开安装包",
        updateReleasesLink: "发布页",
        settingsAppearance: "外观主题",
        settingsSystem: "跟随系统",
        settingsLight: "浅色",
        settingsDark: "深色",
        settingsInputTitle: "键盘与输入",
        settingsCmdCtrlRemap: "控制 Windows / Linux 主机时交换 Command 与 Control",
        settingsCmdCtrlRemapHint: "自动将 ⌘C/⌘V/⌘A 映射为远程 Ctrl 快捷键，同时保留本地热键。",
        settingsColorTitle: "显示与色彩管线",
        settingsXdrColorHint: "零拷贝 AVSampleBufferDisplayLayer 对 8-bit SDR 标记 sRGB (1-13-1) 曲线，并在 Mini-LED XDR 屏幕上原生透传 10-bit PQ HDR。",
        isChinese: true
    )
}
