import Foundation

public enum FixtureFactory {
    public static func makeCoherenceState(isFixtureStage: Bool) -> CoherenceState {
        CoherenceState(
            screenWidth: 2560,
            screenHeight: 1440,
            windows: [
                CoherenceWindowDescriptor(
                    windowId: 1001,
                    ownerId: nil,
                    pid: 4120,
                    title: "coherence.rs — Visual Studio Code",
                    appName: "Visual Studio Code",
                    bounds: CoherenceWindowRect(x: 120, y: 80, width: 1120, height: 700),
                    zOrder: 3,
                    state: .normal,
                    isPopup: false,
                    isFocused: true
                ),
                CoherenceWindowDescriptor(
                    windowId: 1002,
                    ownerId: 1001,
                    pid: 4120,
                    title: "Quick Actions",
                    appName: "Visual Studio Code",
                    bounds: CoherenceWindowRect(x: 420, y: 240, width: 240, height: 152),
                    zOrder: 4,
                    state: .normal,
                    isPopup: true,
                    isFocused: false
                ),
                CoherenceWindowDescriptor(
                    windowId: 1003,
                    ownerId: nil,
                    pid: 5192,
                    title: "Windows Terminal — pwsh",
                    appName: "Windows Terminal",
                    bounds: CoherenceWindowRect(x: 1320, y: 140, width: 860, height: 472),
                    zOrder: 2,
                    state: .normal,
                    isPopup: false,
                    isFocused: false
                ),
            ],
            apps: [
                CoherenceAppEntry(id: "vscode", name: "Visual Studio Code", execHint: "code"),
                CoherenceAppEntry(id: "terminal", name: "Windows Terminal", execHint: "wt.exe"),
                CoherenceAppEntry(id: "explorer", name: "File Explorer", execHint: "explorer.exe"),
                CoherenceAppEntry(id: "blender", name: "Blender 4.3", execHint: "blender.exe"),
                CoherenceAppEntry(id: "figma", name: "Figma Desktop", execHint: "figma.exe"),
            ],
            launcherOpen: true,
            isFixtureStage: isFixtureStage
        )
    }

    @MainActor
    public static func apply(scene: String, to store: AppStore) {
        // Strict RFC 5737 fixture addresses & masked pairing codes — never real user data.
        store.user = AccountUser(
            id: "user-fixture",
            username: "alex",
            displayName: "Alex Chen",
            totpEnabled: true,
            serverUrl: "https://tower.example.invalid"
        )

        let studioMac = DeviceRecord(
            deviceId: "dev-studio-01",
            name: "Studio Mac",
            platform: "macos",
            hostAddress: "198.51.100.14:47821",
            pairingCode: "FXTR-MASK-0001",
            sharing: true,
            viewOnly: false,
            displayLabel: "Liquid Retina XDR · 2560 × 1440",
            online: true,
            groupName: "Studio",
            ownerName: nil,
            macAddress: "AA:BB:CC:DD:EE:14",
            encoderHint: "VideoToolbox HEVC",
            isThisDevice: false
        )
        let renderRig = DeviceRecord(
            deviceId: "dev-render-03",
            name: "Render Rig",
            platform: "linux",
            hostAddress: "198.51.100.28:47821",
            pairingCode: "FXTR-MASK-0002",
            sharing: true,
            viewOnly: false,
            displayLabel: "Main Display · 1920 × 1080",
            online: true,
            groupName: "Studio",
            ownerName: nil,
            macAddress: "AA:BB:CC:DD:EE:28",
            encoderHint: "NVENC AV1",
            isThisDevice: false
        )
        let labWorkstation = DeviceRecord(
            deviceId: "dev-lab-02",
            name: "Lab Workstation",
            platform: "windows",
            hostAddress: "198.51.100.42:47821",
            pairingCode: nil,
            sharing: false,
            viewOnly: false,
            displayLabel: "",
            online: false,
            groupName: "Office",
            ownerName: nil,
            macAddress: "AA:BB:CC:DD:EE:42",
            encoderHint: "NVENC HEVC",
            isThisDevice: false
        )
        let sharedHost = DeviceRecord(
            deviceId: "dev-design-04",
            name: "Design Display",
            platform: "macos",
            hostAddress: "198.51.100.64:47821",
            pairingCode: "FXTR-MASK-0004",
            sharing: true,
            viewOnly: true,
            displayLabel: "Pro Display XDR · 3840 × 2160",
            online: true,
            groupName: nil,
            ownerName: "Maya Lin",
            macAddress: nil,
            encoderHint: "VideoToolbox HEVC",
            isThisDevice: false
        )

        store.devices = [studioMac, renderRig, labWorkstation, sharedHost]
        store.nearbyHosts = [
            NearbyHost(
                hostName: "Studio Mac",
                platform: "macos",
                address: "198.51.100.14:47821",
                displayLabel: "Liquid Retina XDR · 2560 × 1440",
                viewOnly: false
            ),
            NearbyHost(
                hostName: "Build Mini",
                platform: "macos",
                address: "198.51.100.19:47821",
                displayLabel: "Virtual Display · 2560 × 1440",
                viewOnly: false
            ),
        ]
        store.connectAddress = "198.51.100.14:47821"
        store.connectCode = "FXTR-MASK-0001"
        store.updatePhase = .available(
            version: "0.5.0",
            notes: "• Native macOS SwiftUI + AVSampleBufferDisplayLayer shell\n• Zero-drop 120Hz/144Hz video during window drag & resize\n• Multi-window Coherence Mode, Instant Replay DVR & Soft KVM",
            assetName: "Remote.rs-0.5.0-macos-arm64.dmg",
            sizeBytes: 24_900_000
        )

        func makeSession(id: UInt64, title: String, hostOs: HostOS, hostAddress: String = "198.51.100.14:47821", deviceId: String? = nil) -> SessionTabState {
            SessionTabState(
                id: id,
                title: title,
                hostAddress: hostAddress,
                hostOs: hostOs,
                status: .live,
                canControl: true,
                controlling: true,
                audioMuted: false,
                micEnabled: false,
                remotePrivacyScreen: true,
                fullscreen: false,
                controlBarHidden: false,
                controlMenuOpen: false,
                activeInset: .none,
                statsHudPinned: false,
                staticFullColorEnabled: true,
                cursorMode: .local,
                resolution: .matchLocal,
                maxFps: 120,
                bitrateMbps: 50,
                framePacing: .lowestLatency,
                hostDisplays: [
                    HostDisplayInfo(id: "d1", label: "Studio Display", width: 2560, height: 1440, isVirtual: false),
                    HostDisplayInfo(id: "d2", label: "Sidecar Virtual", width: 2560, height: 1600, isVirtual: true),
                ],
                activeDisplayId: "d1",
                telemetry: SessionTelemetry(
                    width: 2560,
                    height: 1440,
                    targetFps: 120,
                    codec: "HEVC",
                    hdr: true,
                    fps: 119.6,
                    videoBps: 36_400_000,
                    netRxBytesPerSec: 4_550_000,
                    netTxBytesPerSec: 62_000,
                    e2eMs: 7.4,
                    e2eP95Ms: 9.8,
                    encodeMs: 2.1,
                    encodeP95Ms: 2.7,
                    decodeMs: 1.4,
                    decodeP95Ms: 1.8,
                    queueMs: 0.6,
                    queueP95Ms: 0.9,
                    jitterMs: 0.3,
                    rttMs: 3.1,
                    rttP95Ms: 3.6,
                    lostPackets: 0,
                    droppedFrames: 0,
                    presentIntervalP95Ms: 9.2,
                    presentIntervalMaxMs: 14.6,
                    presentStutters: 1,
                    mailboxOverwrites: 0,
                    connectedGamepads: 1,
                    cadence: PresentCadenceStats(
                        presentedFps: 119.6,
                        p50Ms: 8.3,
                        p95Ms: 9.2,
                        p99Ms: 12.1,
                        maxMs: 14.6,
                        bucketUnder10: 572,
                        bucket10to14: 26,
                        bucket14to22: 1,
                        bucketOver22: 0,
                        stutter14Ms: 1,
                        stutter22Ms: 0,
                        mailboxSkips: 0,
                        enqueueCostP95Us: 84,
                        displayHz: 119.9,
                        displayMaxHz: 120,
                        vsyncP95Ms: 8.5,
                        vsyncMaxMs: 9.1,
                        sampleCount: 599
                    )
                ),
                transferProgress: nil,
                largeClipboardPrompt: nil,
                replayPreset: .secs60,
                rewind: nil,
                savedClipToast: nil,
                coherence: nil,
                reconnecting: nil,
                syntheticBackdrop: true,
                errorMessage: nil,
                deviceId: deviceId
            )
        }

        store.sessions = []
        store.pendingApprovals = []
        store.updatePopoverOpen = false
        store.detachAllAgentAttachments()
        store.agentMachines = AgentFixtures.sampleMachines()
        store.agentSplitLayout = SplitPaneLayout()
        store.agentFilePutBanner = nil

        switch scene {
        case "home", "device":
            store.activeTab = .home
            store.homeSection = .device("dev-studio-01")

        case "connect":
            store.activeTab = .home
            store.homeSection = .connect
            store.advancedOptionsOpen = true

        case "share":
            store.activeTab = .home
            store.homeSection = .share
            store.share.isSharing = true
            store.share.connectedViewers = 1

        case "kvm-sidecar":
            store.activeTab = .home
            store.homeSection = .kvmSidecar
            store.kvmSidecar.sidecarTargetId = "dev-studio-01"
            store.kvmSidecar.sidecarPlacement = .right
            store.kvmSidecar.sidecarResolution = .matchLocal
            store.kvmSidecar.kvmEnabled = true
            store.kvmSidecar.edges = [
                .right: KvmPeerEdgeConfig(
                    peerId: "dev-studio-01",
                    peerLabel: "Studio Mac",
                    peerAddress: "198.51.100.14:47821",
                    edge: .right,
                    enabled: true
                ),
                .left: KvmPeerEdgeConfig(
                    peerId: "dev-render-03",
                    peerLabel: "Render Rig",
                    peerAddress: "198.51.100.28:47821",
                    edge: .left,
                    enabled: true
                ),
            ]

        case "wol-offline":
            store.activeTab = .home
            store.homeSection = .device("dev-lab-02")
            store.wolFeedback = ("dev-lab-02", store.strings.fmtWolSent("AA:BB:CC:DD:EE:42"), false)

        case "settings":
            store.activeTab = .home
            store.homeSection = .settings

        case "update-popover":
            store.activeTab = .home
            store.homeSection = .device("dev-studio-01")
            store.updatePopoverOpen = true

        case "approval-modal":
            store.activeTab = .home
            store.homeSection = .share
            store.share.isSharing = true
            store.pendingApprovals = [
                PendingApprovalRequest(
                    requestId: "req-fixture-01",
                    requester: "Maya Lin (MacBook Pro)",
                    sourceIp: "198.51.100.77",
                    requestedViewOnly: false,
                    remainingSecs: 24,
                    totalSecs: 30
                ),
            ]

        case "session", "session-transfer":
            var tab = makeSession(id: 1, title: "Studio Mac", hostOs: .macos)
            tab.controlMenuOpen = true
            tab.statsHudPinned = true
            tab.transferProgress = TransferProgress(
                transferId: 1,
                fileName: "project-assets-q4.zip",
                fileIndex: 2,
                totalFiles: 3,
                bytesSent: 19_293_798,
                totalBytes: 30_198_988,
                speedBytesPerSec: 14.2 * 1024 * 1024
            )
            tab.largeClipboardPrompt = LargeClipboardPrompt(fileCount: 2, totalBytes: 96_888_422)
            store.sessions = [tab]
            store.activeTab = .session(1)

        case "session-stats":
            var tab = makeSession(id: 1, title: "Studio Mac", hostOs: .macos)
            tab.controlMenuOpen = true
            tab.activeInset = .stats
            tab.statsHudPinned = false
            store.sessions = [tab]
            store.activeTab = .session(1)

        case "session-replay":
            var tab = makeSession(id: 1, title: "Studio Mac", hostOs: .macos)
            tab.controlMenuOpen = true
            tab.activeInset = .replay
            tab.replayPreset = .secs60
            tab.rewind = RewindState(
                durationSecs: 60,
                behindLiveSecs: 14.2,
                playing: false,
                keyframeFractions: [0.06, 0.21, 0.39, 0.56, 0.74, 0.89]
            )
            tab.savedClipToast = SavedClipToast(
                fileName: "Remote.rs-Replay-20261130-142500.mp4",
                fullPath: "/Users/demo/Movies/Remote.rs/Remote.rs-Replay-20261130-142500.mp4",
                durationSecs: 60,
                sizeBytes: 44_879_052
            )
            store.sessions = [tab]
            store.activeTab = .session(1)

        case "session-coherence":
            var tab = makeSession(id: 1, title: "Lab Workstation", hostOs: .windows)
            tab.coherence = makeCoherenceState(isFixtureStage: true)
            store.sessions = [tab]
            store.activeTab = .session(1)

        case "agents":
            let renderSession = makeSession(
                id: 1,
                title: "Render Rig",
                hostOs: .linux,
                hostAddress: "198.51.100.28:47821",
                deviceId: "dev-render-03"
            )
            store.sessions = [renderSession]

            let localPaneId = PaneID()
            let remotePaneId = PaneID()
            let desktopPaneId = PaneID()

            let rightSplit = SplitNode.split(
                id: UUID(),
                axis: .vertical,
                ratio: 0.54,
                first: .leaf(
                    id: remotePaneId,
                    content: .agentTerminal(machineId: "dev-render-03", terminalAddress: "t-linux-cargo")
                ),
                second: .leaf(
                    id: desktopPaneId,
                    content: .remoteDesktop(deviceId: "dev-render-03", sessionId: 1)
                )
            )
            let rootSplit = SplitNode.split(
                id: UUID(),
                axis: .horizontal,
                ratio: 0.55,
                first: .leaf(
                    id: localPaneId,
                    content: .agentTerminal(machineId: "local", terminalAddress: "t-local-claude")
                ),
                second: rightSplit
            )
            store.agentSplitLayout = SplitPaneLayout(root: rootSplit, focusedPaneId: localPaneId)
            store.agentFilePutBanner = AgentFixtures.sampleFilePutResult()

            let termPalette: GhosttyTerminalPalette = store.themePreference == .light ? .light : .dark
            let claudeAnsi = """
            \u{1B}[1;38;2;96;165;250m╭─ Claude Code · v0.5.0 Console ───────────────╮\u{1B}[0m\r\n\
            \u{1B}[2m│\u{1B}[0m \u{1B}[36m~/code/remoters\u{1B}[0m  \u{1B}[33mmain\u{1B}[0m  \u{1B}[32mherdr-core 0.4.2\u{1B}[0m      \u{1B}[2m│\u{1B}[0m\r\n\
            \u{1B}[1;38;2;96;165;250m╰──────────────────────────────────────────────╯\u{1B}[0m\r\n\r\n\
            \u{1B}[1m●\u{1B}[0m \u{1B}[1mEdited\u{1B}[0m \u{1B}[36mBridge/EngineBridge.swift\u{1B}[0m\r\n\
            \u{1B}[32m  + var onAgentOutput: (UInt64, Data) -> Void\u{1B}[0m\r\n\
            \u{1B}[32m  + func agentAttachTerminal(...) -> UInt64\u{1B}[0m\r\n\
            \u{1B}[32m  + func decodeAgentEvent() -> EngineAgentEvent?\u{1B}[0m\r\n\r\n\
            \u{1B}[1m●\u{1B}[0m \u{1B}[1mEdited\u{1B}[0m \u{1B}[36mState/AppStore.swift\u{1B}[0m\r\n\
            \u{1B}[32m  + 14 additive v1 C-ABI wrappers + raw PTY\u{1B}[0m\r\n\
            \u{1B}[32m  + Auto-connect local hc & remote AUX_AGENT\u{1B}[0m\r\n\r\n\
            \u{1B}[1;33m⚠ Permission Requested\u{1B}[0m\r\n\
            \u{1B}[38;2;245;158;11m  Bash:\u{1B}[0m swift test --filter AgentsConsoleTests\r\n\
            \u{1B}[2m  1. Yes, allow   2. Always   3. Deny\u{1B}[0m\r\n\r\n\
            \u{1B}[1;32m❯\u{1B}[0m \u{1B}[7m \u{1B}[0m
            """
            store.seedFixtureAgentTerminalSession(
                paneId: localPaneId,
                machineId: "local",
                terminalAddress: "t-local-claude",
                initialAnsi: claudeAnsi,
                palette: termPalette,
                cols: 56,
                rows: 28
            )

            let cargoAnsi = """
            \u{1B}[1;35malex@render-rig\u{1B}[0m:\u{1B}[36m~/work/remoters\u{1B}[0m$ cargo test\r\n\
            \u{1B}[1;32m   Compiling\u{1B}[0m remoters-desktop-engine v0.5.0\r\n\
            \u{1B}[1;32m    Finished\u{1B}[0m `test` target(s) in 4.18s\r\n\
            \u{1B}[1;32m     Running\u{1B}[0m unittests herdr::*\r\n\r\n\
            test herdr::protocol::frame_codec ... \u{1B}[1;32mok\u{1B}[0m\r\n\
            test herdr::protocol::status_notif ... \u{1B}[1;32mok\u{1B}[0m\r\n\
            test herdr::client::live_hc_framed ... \u{1B}[1;32mok\u{1B}[0m\r\n\r\n\
            test result: \u{1B}[1;32mok\u{1B}[0m. 3 passed; 0 failed (0.42s)\r\n\
            \u{1B}[2m[AUX_AGENT RTT 2.4ms · 198.51.100.28]\u{1B}[0m\r\n
            """
            store.seedFixtureAgentTerminalSession(
                paneId: remotePaneId,
                machineId: "dev-render-03",
                terminalAddress: "t-linux-cargo",
                initialAnsi: cargoAnsi,
                palette: termPalette,
                cols: 48,
                rows: 16
            )

            store.activeTab = .agents

        case "session-reconnecting":
            var tab = makeSession(id: 1, title: "Studio Mac", hostOs: .macos)
            tab.status = .reconnecting
            tab.syntheticBackdrop = false
            tab.reconnecting = ReconnectingState(
                attempt: 2,
                maxAttempts: 6,
                lastError: "Connection timed out after network interface change.",
                dialing: false
            )
            store.sessions = [tab]
            store.activeTab = .session(1)

        default:
            store.activeTab = .home
            store.homeSection = .device("dev-studio-01")
        }
    }
}
