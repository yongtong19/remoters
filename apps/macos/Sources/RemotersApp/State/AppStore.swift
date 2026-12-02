import AppKit
import CRemotersDesktop
import Foundation
import Observation
import UniformTypeIdentifiers

@MainActor
@Observable
public final class AppStore {
    public let bridge: EngineBridge

    // Global appearance & i18n
    public var locale: AppLocale = .en
    public var themePreference: ThemePreference = .system
    public var swapCmdCtrlForNonMac: Bool = false
    public var defaultCodec: CodecPreference = .auto
    public var defaultHdrEnabled: Bool = false
    public var defaultMaxFps: Int? = 120
    public var defaultBitrateMbps: Int? = nil
    public var defaultFramePacing: FramePacingMode = .lowestLatency
    public var defaultResolution: ViewerResolutionOption = .matchLocal

    // Navigation & Tabs
    public var activeTab: ActiveTab = .home
    public var homeSection: HomeSection = .connect
    public var sessions: [SessionTabState] = []
    public var isFullScreen: Bool = false

    /// Hides the custom top tab bar in true macOS fullscreen during an active full-desktop
    /// remote session so the video canvas fills 100% edge-to-edge of the display.
    /// Keeps the tab bar visible on the Home tab and during Coherence mode so navigation works.
    public var shouldHideTitleBar: Bool {
        guard isFullScreen, let session = activeSession else { return false }
        return session.coherence == nil
    }

    public var hasActiveLiveCoherence: Bool {
        sessions.contains { $0.coherence != nil && $0.coherence?.isFixtureStage == false }
    }

    @ObservationIgnored public var onToggleFullScreen: (() -> Void)?
    @ObservationIgnored public var onHostSharingChanged: ((Bool) -> Void)?

    // Account, Devices & Nearby LAN
    public var user: AccountUser? = nil
    public var localDeviceId: String = ""
    public var devices: [DeviceRecord] = []
    public var nearbyHosts: [NearbyHost] = []
    public var pendingRemoveDeviceId: String? = nil
    public var wolBusyDeviceId: String? = nil
    public var wolFeedback: (deviceId: String, message: String, isError: Bool)? = nil

    // Connect form
    public var connectAddress: String = ""
    public var connectCode: String = ""
    public var advancedOptionsOpen: Bool = false

    // Auth form
    public var authRegisterMode: Bool = false
    public var authServerUrl: String = ""
    public var authUsername: String = ""
    public var authDisplayName: String = ""
    public var authInviteCode: String = ""
    public var authPassword: String = ""
    public var authTotpCode: String = ""
    public var authShowPassword: Bool = false
    public var authBusy: Bool = false
    public var authError: String? = nil
    public var authNeedsTotp: Bool = false

    // Host Share, KVM/Sidecar, Approvals, Updates
    public var share: ShareConfig = ShareConfig()
    public var kvmSidecar: KvmSidecarState = KvmSidecarState()
    public var pendingApprovals: [PendingApprovalRequest] = []
    public var updatePhase: UpdatePhase = .idle
    public var updatePopoverOpen: Bool = false
    public var statusBanner: (message: String, isError: Bool)? = nil

    // Device Preview Thumbnails (shared disk cache + live /api/preview refresh)
    public var configDirPath: String = ""
    public var devicePreviews: [String: NSImage] = [:]
    public var previewLoadingKeys: Set<String> = []
    @ObservationIgnored private var previewUpdatedAt: [String: Date] = [:]
    @ObservationIgnored private var previewLastAttempt: [String: Date] = [:]

    public var isLiveMode: Bool { isLiveBootstrapped }

    @ObservationIgnored nonisolated(unsafe) private var wakeHandlerId: UUID?
    @ObservationIgnored private var pollTimer: Timer?
    @ObservationIgnored private var clipboardTimer: Timer?
    @ObservationIgnored private var pollTickCount: Int = 0
    @ObservationIgnored internal let clipboardSync: ClipboardSyncManager
    @ObservationIgnored private var pendingLargeClipboardPaths: [UInt64: [String]] = [:]
    @ObservationIgnored private var isLiveBootstrapped: Bool = false
    private var eventDrainScheduled = false
    private var nextLocalSessionId: UInt64 = 100
    @ObservationIgnored private var coherenceManagers: [UInt64: CoherenceWindowManager] = [:]
    @ObservationIgnored private var lastRewindLocalSeekAt: [UInt64: Date] = [:]
    @ObservationIgnored private var lastRewindSeekSentAt: [UInt64: Date] = [:]

    public func coherenceManager(for sessionId: UInt64) -> CoherenceWindowManager {
        if let existing = coherenceManagers[sessionId] {
            return existing
        }
        let mgr = CoherenceWindowManager()
        mgr.configure(bridge: bridge, sessionId: sessionId)
        coherenceManagers[sessionId] = mgr
        return mgr
    }

    public var strings: L10nStrings { L10nStrings.forLocale(locale) }

    public var activeSessionIndex: Int? {
        guard case .session(let sid) = activeTab else { return nil }
        return sessions.firstIndex { $0.id == sid }
    }

    public var activeSession: SessionTabState? {
        guard let idx = activeSessionIndex else { return nil }
        return sessions[idx]
    }

    public func session(for sessionId: UInt64) -> SessionTabState? {
        sessions.first { $0.id == sessionId }
    }

    public init(
        bridge: EngineBridge = EngineBridge(),
        clipboardSync: ClipboardSyncManager? = nil
    ) {
        self.bridge = bridge
        self.clipboardSync = clipboardSync ?? ClipboardSyncManager()
        let weakSelf = WeakStoreRef(self)
        self.wakeHandlerId = bridge.addWakeHandler {
            // Schedule non-video UI event drain on MainActor in .common runloop modes
            // without ever starving video presentation.
            CFRunLoopPerformBlock(CFRunLoopGetMain(), CFRunLoopMode.commonModes.rawValue) {
                MainActor.assumeIsolated {
                    weakSelf.value?.scheduleEventDrain()
                }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
    }

    deinit {
        if let id = wakeHandlerId {
            bridge.removeWakeHandler(id)
        }
    }

    // MARK: - Live Engine Bootstrap & Periodic Polling

    public func bootstrapLiveEngine() {
        isLiveBootstrapped = true
        loadSettingsFromEngine()
        loadLocalNetworkAndDisplaysFromEngine()
        syncAccountFromEngine()
        syncHostFromEngine()
        syncDiscoveryFromEngine()

        bridge.pollServiceStatus()
        bridge.refreshDiscovery()
        if user != nil {
            bridge.refreshDevices()
        }

        // Drain any synchronous startup events before the first window renders.
        scheduleEventDrain()

        pollTimer?.invalidate()
        let weakSelf = WeakStoreRef(self)
        let timer = Timer(timeInterval: 1.0, repeats: true) { _ in
            Task { @MainActor in
                weakSelf.value?.onPollTick()
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        self.pollTimer = timer

        clipboardTimer?.invalidate()
        let clipTimer = Timer(timeInterval: 0.25, repeats: true) { _ in
            Task { @MainActor in
                weakSelf.value?.syncLocalClipboardIfNeeded()
            }
        }
        RunLoop.main.add(clipTimer, forMode: .common)
        self.clipboardTimer = clipTimer
    }

    public func stopLiveTimers() {
        pollTimer?.invalidate()
        pollTimer = nil
        clipboardTimer?.invalidate()
        clipboardTimer = nil
    }

    private func onPollTick() {
        pollTickCount += 1
        // Drain any pending engine events safely.
        scheduleEventDrain()

        // Update live telemetry at 1 Hz only while the HUD or control menu is visible,
        // otherwise sample lightly every 4 s to avoid unnecessary SwiftUI tree diffs.
        if let idx = activeSessionIndex {
            let session = sessions[idx]
            let needsFastTelemetry = session.statsHudPinned || session.controlMenuOpen
            if !session.syntheticBackdrop,
               session.status == .live,
               (needsFastTelemetry || pollTickCount % 4 == 0),
               let json = bridge.getSessionTelemetryJSON(sessionId: session.id),
               let obj = parseJSONDict(json) {
                applyTelemetryDict(obj, at: idx)
            }
        }

        // Periodically refresh LAN discovery & account devices while on Home tab.
        if activeTab == .home, pollTickCount % 8 == 0 {
            bridge.refreshDiscovery()
            if user != nil {
                bridge.refreshDevices()
            }
        }
    }

    private func scheduleEventDrain() {
        guard !eventDrainScheduled else { return }
        eventDrainScheduled = true
        let events = bridge.drainEvents()
        eventDrainScheduled = false
        for event in events {
            handleEngineEvent(event)
        }
    }

    internal func handleEngineEvent(_ event: EngineEventPacket) {
        // Video frames (REMOTERS_EVENT_SESSION_VIDEO_FRAME_READY / REWIND_FRAME_READY)
        // are handled directly by OffMainVideoPresenter on GCD so SwiftUI never diffs on frames.
        if event.kind == UInt32(REMOTERS_EVENT_SESSION_VIDEO_FRAME_READY)
            || event.kind == UInt32(REMOTERS_EVENT_REPLAY_REWIND_FRAME_READY) {
            return
        }

        let dict = event.payloadJSON.flatMap(parseJSONDict)
        let array = event.payloadJSON.flatMap(parseJSONArray)

        switch event.kind {
        // Account & Control Tower
        case UInt32(REMOTERS_EVENT_ACCOUNT_AUTH_BUSY):
            if let busy = dict?["busy"] as? Bool {
                authBusy = busy
            }
        case UInt32(REMOTERS_EVENT_ACCOUNT_SIGNED_IN):
            authBusy = false
            authError = nil
            authNeedsTotp = false
            authPassword = ""
            authTotpCode = ""
            authInviteCode = ""
            syncAccountFromEngine()
            bridge.refreshDevices()
            if homeSection == .auth {
                homeSection = .connect
            }
        case UInt32(REMOTERS_EVENT_ACCOUNT_SIGNED_OUT):
            authBusy = false
            user = nil
            devices = []
            homeSection = .auth
        case UInt32(REMOTERS_EVENT_ACCOUNT_TOTP_REQUIRED):
            authBusy = false
            authNeedsTotp = true
            authError = (dict?["message"] as? String) ?? "Two-factor authentication code required."
        case UInt32(REMOTERS_EVENT_ACCOUNT_AUTH_ERROR):
            authBusy = false
            authError = (dict?["error"] as? String) ?? "Authentication failed."
        case UInt32(REMOTERS_EVENT_ACCOUNT_DEVICES_UPDATED):
            if let array {
                applyDevicesArray(array)
            } else {
                syncAccountFromEngine()
            }
        case UInt32(REMOTERS_EVENT_ACCOUNT_DEVICES_SYNC_FAILED),
             UInt32(REMOTERS_EVENT_ACCOUNT_ACTION_ERROR):
            if let err = dict?["error"] as? String {
                statusBanner = (err, true)
            }
        case UInt32(REMOTERS_EVENT_ACCOUNT_DEVICE_REMOVED):
            if let devId = dict?["device_id"] as? String {
                devices.removeAll { $0.deviceId == devId }
                if case .device(let current) = homeSection, current == devId {
                    homeSection = .connect
                }
            }
        case UInt32(REMOTERS_EVENT_ACCOUNT_WOL_RESULT):
            let devId = (dict?["device_id"] as? String) ?? ""
            if wolBusyDeviceId == devId { wolBusyDeviceId = nil }
            if let ok = dict?["ok"] as? Bool, ok {
                let mac = (dict?["mac_address"] as? String) ?? "MAC"
                wolFeedback = (devId, strings.fmtWolSent(mac), false)
            } else if let err = dict?["error"] as? String {
                wolFeedback = (devId, err, true)
            }

        // LAN Discovery
        case UInt32(REMOTERS_EVENT_DISCOVERY_HOSTS_UPDATED):
            if let array {
                applyNearbyArray(array)
            } else {
                syncDiscoveryFromEngine()
            }

        // Host Sharing & Service
        case UInt32(REMOTERS_EVENT_HOST_STATE_CHANGED),
             UInt32(REMOTERS_EVENT_HOST_PEERS_CHANGED),
             UInt32(REMOTERS_EVENT_HOST_APPROVALS_CHANGED),
             UInt32(REMOTERS_EVENT_SERVICE_SNAPSHOT_UPDATED):
            syncHostFromEngine()
        case UInt32(REMOTERS_EVENT_HOST_ERROR):
            if let err = dict?["error"] as? String {
                statusBanner = (err, true)
            }
            syncHostFromEngine()

        // Viewer Session Events
        case UInt32(REMOTERS_EVENT_SESSION_STATE_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                applySessionStateDict(dict, at: idx)
            }
        case UInt32(REMOTERS_EVENT_SESSION_HOST_DISPLAYS):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                if let list = dict["displays"] as? [[String: Any]] {
                    sessions[idx].hostDisplays = list.compactMap { parseHostDisplay($0) }
                }
                if let activeId = dict["active_id"] as? String, !activeId.isEmpty {
                    sessions[idx].activeDisplayId = activeId
                }
            }
        case UInt32(REMOTERS_EVENT_SESSION_TELEMETRY_UPDATED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                applyTelemetryDict(dict, at: idx)
            }
        case UInt32(REMOTERS_EVENT_SESSION_CURSOR_UPDATED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }),
               let shape = dict?["shape"] as? String, !shape.isEmpty {
                sessions[idx].remoteCursor = RemoteCursorPayload(
                    shape: shape,
                    customWidth: (dict?["custom_width"] as? NSNumber)?.intValue,
                    customHeight: (dict?["custom_height"] as? NSNumber)?.intValue,
                    hotspotX: (dict?["hotspot_x"] as? NSNumber)?.intValue,
                    hotspotY: (dict?["hotspot_y"] as? NSNumber)?.intValue,
                    customRgbaBase64: dict?["custom_rgba_base64"] as? String
                )
            }
        case UInt32(REMOTERS_EVENT_SESSION_PRIVACY_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }),
               let enabled = dict?["enabled"] as? Bool {
                sessions[idx].remotePrivacyScreen = enabled
            }
        case UInt32(REMOTERS_EVENT_SESSION_MIC_STATUS_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }),
               let enabled = dict?["enabled"] as? Bool {
                sessions[idx].micEnabled = enabled
            }
        case UInt32(REMOTERS_EVENT_SESSION_CLIPBOARD_RECEIVED):
            guard let dict,
                  sessions.contains(where: { $0.id == event.sessionId && $0.canControl }),
                  let kind = dict["kind"] as? String else { break }
            switch kind {
            case "text":
                if let text = dict["text"] as? String, !text.isEmpty {
                    clipboardSync.writeRemoteText(text)
                }
            case "image":
                if let formatNum = (dict["format"] as? NSNumber)?.uint8Value,
                   let dataB64 = dict["data_b64"] as? String,
                   let imageData = Data(base64Encoded: dataB64),
                   !imageData.isEmpty {
                    clipboardSync.writeRemoteImage(format: formatNum, data: imageData)
                }
            default:
                break
            }
        case UInt32(REMOTERS_EVENT_SESSION_CLIPBOARD_FILES):
            guard let json = event.payloadJSON,
                  let data = json.data(using: .utf8),
                  let rawList = (try? JSONSerialization.jsonObject(with: data)) as? [String],
                  sessions.contains(where: { $0.id == event.sessionId && $0.canControl }) else { break }
            let paths = rawList.filter { !$0.isEmpty }
            if !paths.isEmpty {
                clipboardSync.writeRemoteFiles(paths)
            }
        case UInt32(REMOTERS_EVENT_SESSION_TRANSFER_PROGRESS):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict,
               let transferId = (dict["transfer_id"] as? NSNumber)?.uint64Value {
                let fileName = (dict["file_name"] as? String) ?? ""
                let fileIndex = (dict["file_index"] as? NSNumber)?.intValue ?? 1
                let totalFiles = (dict["total_files"] as? NSNumber)?.intValue ?? 1
                let bytesSent = (dict["bytes_sent"] as? NSNumber)?.uint64Value ?? 0
                let totalBytes = (dict["total_bytes"] as? NSNumber)?.uint64Value ?? 0
                let speed = (dict["speed_bytes_per_sec"] as? NSNumber)?.doubleValue ?? 0
                sessions[idx].transferProgress = TransferProgress(
                    transferId: transferId,
                    fileName: fileName,
                    fileIndex: fileIndex,
                    totalFiles: totalFiles,
                    bytesSent: bytesSent,
                    totalBytes: totalBytes,
                    speedBytesPerSec: speed
                )
            }
        case UInt32(REMOTERS_EVENT_SESSION_TRANSFER_FINISHED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }) {
                sessions[idx].transferProgress = nil
                if let err = dict?["error"] as? String, !err.isEmpty {
                    statusBanner = (err, true)
                } else if let msg = dict?["message"] as? String, !msg.isEmpty {
                    statusBanner = (msg, false)
                }
            }

        // Coherence Mode
        case UInt32(REMOTERS_EVENT_COHERENCE_WINDOWS_UPDATED),
             UInt32(REMOTERS_EVENT_COHERENCE_MODE_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                applyCoherenceSnapshot(dict, at: idx)
            }
        case UInt32(REMOTERS_EVENT_COHERENCE_APPS_LIST_UPDATED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let array {
                let apps = array.compactMap { CoherenceAppEntry.fromJSONDict($0) }
                sessions[idx].coherence?.apps = apps
            }

        // Instant Replay
        case UInt32(REMOTERS_EVENT_REPLAY_STATUS_UPDATED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                applyReplayStatus(dict, at: idx)
            }
        case UInt32(REMOTERS_EVENT_REPLAY_CLIP_SAVED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }), let dict {
                let path = (dict["path"] as? String) ?? ""
                let name = URL(fileURLWithPath: path).lastPathComponent
                let secs = (dict["duration_secs"] as? NSNumber)?.intValue ?? 60
                let size = (dict["size_bytes"] as? NSNumber)?.uint64Value ?? 0
                sessions[idx].savedClipToast = SavedClipToast(
                    fileName: name.isEmpty ? "Remote.rs-Replay.mp4" : name,
                    fullPath: path,
                    durationSecs: secs,
                    sizeBytes: size
                )
            }
        case UInt32(REMOTERS_EVENT_REPLAY_CLIP_SAVE_FAILED):
            if let err = dict?["error"] as? String {
                statusBanner = (err, true)
            }

        default:
            break
        }
    }

    // MARK: - Actions

    public func setLocale(_ next: AppLocale) {
        locale = next
        bridge.setLocale(next)
    }

    public func setTheme(_ next: ThemePreference) {
        themePreference = next
        bridge.setTheme(next)
        NSApp?.appearance = next.nsAppearance
    }

    public func toggleLightDark(currentIsDark: Bool) {
        setTheme(currentIsDark ? .light : .dark)
    }

    public func setFullScreen(_ fullScreen: Bool) {
        if isFullScreen != fullScreen {
            isFullScreen = fullScreen
        }
        for idx in sessions.indices where sessions[idx].fullscreen != fullScreen {
            sessions[idx].fullscreen = fullScreen
        }
    }

    public func toggleFullScreen() {
        updateActiveSession { $0.controlMenuOpen = false }
        if let onToggleFullScreen {
            onToggleFullScreen()
        } else if let window = NSApp?.keyWindow ?? NSApp?.mainWindow {
            window.toggleFullScreen(nil)
        } else {
            setFullScreen(!isFullScreen)
        }
    }

    public func copyToClipboard(_ text: String, feedback: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        statusBanner = (feedback, false)
    }

    private func targetClipboardSessionId(preferredSessionId: UInt64? = nil) -> UInt64? {
        if let preferredSessionId,
           let preferred = sessions.first(where: {
               $0.id == preferredSessionId && $0.status == .live && $0.canControl && $0.controlling && !$0.syntheticBackdrop
           }) {
            return preferred.id
        }
        if let active = activeSession,
           active.status == .live,
           active.canControl,
           active.controlling,
           !active.syntheticBackdrop {
            return active.id
        }
        return sessions.first(where: {
            $0.status == .live && $0.canControl && $0.controlling && !$0.syntheticBackdrop
        })?.id
    }

    public func syncLocalClipboardIfNeeded(preferredSessionId: UInt64? = nil) {
        guard let sessionId = targetClipboardSessionId(preferredSessionId: preferredSessionId) else {
            return
        }
        guard let payload = clipboardSync.pollLocalChange() else { return }
        switch payload {
        case .text(let text):
            bridge.sendClipboardText(sessionId: sessionId, text: text)
        case .image(let format, let data):
            bridge.sendClipboardImage(sessionId: sessionId, format: format, data: data)
        case .files(let paths):
            pendingLargeClipboardPaths.removeValue(forKey: sessionId)
            updateSession(sessionId) { $0.largeClipboardPrompt = nil }
            bridge.sendFiles(sessionId: sessionId, paths: paths, isClipboard: true)
        case .largeFiles(let paths, let count, let totalBytes):
            pendingLargeClipboardPaths[sessionId] = paths
            updateSession(sessionId) {
                $0.largeClipboardPrompt = LargeClipboardPrompt(fileCount: count, totalBytes: totalBytes)
            }
        }
    }

    public func flushLocalClipboardForPaste(sessionId: UInt64) {
        syncLocalClipboardIfNeeded(preferredSessionId: sessionId)
    }

    public func confirmLargeClipboardSend(sessionId: UInt64) {
        let paths = pendingLargeClipboardPaths.removeValue(forKey: sessionId) ?? []
        updateSession(sessionId) { $0.largeClipboardPrompt = nil }
        guard !paths.isEmpty else { return }
        bridge.sendFiles(sessionId: sessionId, paths: paths, isClipboard: true)
    }

    public func dismissLargeClipboardPrompt(sessionId: UInt64) {
        pendingLargeClipboardPaths.removeValue(forKey: sessionId)
        updateSession(sessionId) { $0.largeClipboardPrompt = nil }
    }

    public func refreshDevicesAndDiscovery() {
        bridge.refreshDiscovery()
        if user != nil {
            bridge.refreshDevices()
        }
        syncDiscoveryFromEngine()
        syncAccountFromEngine()
    }

    public func submitAuth() {
        let server = authServerUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let username = authUsername.trimmingCharacters(in: .whitespacesAndNewlines)
        let password = authPassword
        guard !server.isEmpty, !username.isEmpty, !password.isEmpty else {
            authError = "Server URL, username, and password are required."
            return
        }
        authError = nil
        authBusy = true
        let trimmedInvite = authInviteCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let res: Result<Void, EngineCallError> = if authRegisterMode {
            bridge.register(
                serverUrl: server,
                username: username,
                password: password,
                displayName: authDisplayName.trimmingCharacters(in: .whitespacesAndNewlines),
                inviteCode: trimmedInvite.isEmpty ? nil : trimmedInvite
            )
        } else {
            bridge.signIn(
                serverUrl: server,
                username: username,
                password: password,
                totpCode: authTotpCode.trimmingCharacters(in: .whitespacesAndNewlines)
            )
        }
        if case .failure(let err) = res {
            authBusy = false
            authError = err.localizedDescription
        }
    }

    public func signOut() {
        bridge.signOut()
        user = nil
        devices = []
        authError = nil
        authNeedsTotp = false
        homeSection = .auth
    }

    public func deleteDevice(_ deviceId: String) {
        bridge.deleteDevice(deviceId: deviceId)
        devices.removeAll { $0.deviceId == deviceId }
        pendingRemoveDeviceId = nil
        homeSection = .connect
    }

    public func openNewSession(
        title: String,
        address: String,
        pairingCode: String? = nil,
        deviceId: String? = nil,
        hostOs: HostOS = .macos
    ) {
        let trimmedAddr = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveCode = (pairingCode ?? connectCode).trimmingCharacters(in: .whitespacesAndNewlines)

        var resolutionDict: [String: Any] = ["mode": defaultResolution.rawValue]
        switch defaultResolution {
        case .matchLocal:
            resolutionDict = ["mode": "match"]
        case .hostDefault:
            resolutionDict = ["mode": "host_default"]
        case .fhd1080:
            resolutionDict = ["mode": "custom", "width": 1920, "height": 1080]
        case .qhd1440:
            resolutionDict = ["mode": "custom", "width": 2560, "height": 1440]
        case .wqxga1600:
            resolutionDict = ["mode": "custom", "width": 2560, "height": 1600]
        case .uhd4k:
            resolutionDict = ["mode": "custom", "width": 3840, "height": 2160]
        }

        var params: [String: Any] = [
            "address": trimmedAddr,
            "pairing_code": effectiveCode,
            "title": title.isEmpty ? trimmedAddr : title,
            "codec_preference": defaultCodec.rawValue,
            "hdr": defaultHdrEnabled,
            "resolution": resolutionDict,
            "frame_pacing": defaultFramePacing == .balanced ? "balanced" : "low_latency",
            "host_os": hostOs.rawValue,
        ]
        if let fps = defaultMaxFps {
            params["fps_cap"] = fps
        }
        if let bitrate = defaultBitrateMbps {
            params["bitrate_mbps"] = bitrate
        }
        if let deviceId, !deviceId.isEmpty {
            params["remote_control_device_id"] = deviceId
        }

        let sid: UInt64
        if isLiveBootstrapped {
            switch bridge.openSessionWithError(params: params) {
            case .success(let openedId):
                sid = openedId
            case .failure(let err):
                statusBanner = (err.localizedDescription, true)
                return
            }
        } else {
            sid = bridge.openSession(params: params) ?? {
                let id = nextLocalSessionId
                nextLocalSessionId += 1
                return id
            }()
        }

        let tab = SessionTabState(
            id: sid,
            title: title.isEmpty ? trimmedAddr : title,
            hostAddress: trimmedAddr,
            hostOs: hostOs,
            status: isLiveBootstrapped ? .connecting : .live,
            canControl: true,
            controlling: true,
            audioMuted: false,
            micEnabled: false,
            remotePrivacyScreen: false,
            fullscreen: isFullScreen,
            controlBarHidden: false,
            controlMenuOpen: false,
            activeInset: .none,
            statsHudPinned: false,
            staticFullColorEnabled: true,
            cursorMode: .local,
            resolution: defaultResolution,
            maxFps: defaultMaxFps,
            bitrateMbps: defaultBitrateMbps,
            framePacing: defaultFramePacing,
            hostDisplays: isLiveBootstrapped ? [] : [
                HostDisplayInfo(id: "main", label: "Display 1", width: 2560, height: 1440, isVirtual: false),
                HostDisplayInfo(id: "virt-1", label: "Virtual Display", width: 2560, height: 1600, isVirtual: true),
            ],
            activeDisplayId: isLiveBootstrapped ? nil : "main",
            telemetry: SessionTelemetry(),
            transferProgress: nil,
            largeClipboardPrompt: nil,
            replayPreset: .off,
            rewind: nil,
            savedClipToast: nil,
            coherence: nil,
            reconnecting: nil,
            syntheticBackdrop: !isLiveBootstrapped,
            errorMessage: nil
        )
        sessions.append(tab)
        activeTab = .session(sid)
    }

    public func closeSession(_ sessionId: UInt64) {
        coherenceManagers[sessionId]?.teardownAll()
        coherenceManagers.removeValue(forKey: sessionId)
        lastRewindLocalSeekAt.removeValue(forKey: sessionId)
        lastRewindSeekSentAt.removeValue(forKey: sessionId)
        bridge.closeSession(sessionId)
        let remaining = sessions.filter { $0.id != sessionId }
        if case .session(let activeId) = activeTab, activeId == sessionId {
            activeTab = remaining.last.map { .session($0.id) } ?? .home
        }
        sessions = remaining
    }

    public func updateActiveSession(_ mutate: (inout SessionTabState) -> Void) {
        guard let idx = activeSessionIndex else { return }
        mutate(&sessions[idx])
    }

    public func updateSession(_ sessionId: UInt64, _ mutate: (inout SessionTabState) -> Void) {
        guard let idx = sessions.firstIndex(where: { $0.id == sessionId }) else { return }
        mutate(&sessions[idx])
    }

    public func toggleActiveAudioMute() {
        updateActiveSession { s in
            s.audioMuted.toggle()
            bridge.setAudioMuted(sessionId: s.id, muted: s.audioMuted)
        }
    }

    public func toggleActiveMic() {
        updateActiveSession { s in
            guard s.canControl else { return }
            s.micEnabled.toggle()
            bridge.setMicEnabled(sessionId: s.id, enabled: s.micEnabled)
        }
    }

    public func toggleActivePrivacy() {
        updateActiveSession { s in
            guard s.canControl else { return }
            s.remotePrivacyScreen.toggle()
            bridge.setRemotePrivacy(sessionId: s.id, enabled: s.remotePrivacyScreen)
        }
    }

    public func toggleActiveCoherence() {
        updateActiveSession { s in
            if s.coherence != nil {
                s.coherence = nil
                bridge.setCoherenceEnabled(sessionId: s.id, enabled: false)
            } else {
                if s.syntheticBackdrop {
                    s.coherence = FixtureFactory.makeCoherenceState(isFixtureStage: true)
                }
                s.controlMenuOpen = false
                bridge.setCoherenceEnabled(sessionId: s.id, enabled: true)
                if !s.syntheticBackdrop {
                    bridge.listCoherenceApps(sessionId: s.id)
                }
            }
        }
    }

    public func focusCoherenceWindow(sessionId: UInt64, windowId: UInt64) {
        bridge.sendCoherenceCommand(
            sessionId: sessionId,
            command: ["type": "focus_window", "window_id": windowId]
        )
        coherenceManagers[sessionId]?.bringWindowToFront(windowId)
    }

    public func setActiveReplayPreset(_ preset: ReplayDurationPreset) {
        updateActiveSession { s in
            s.replayPreset = preset
            if !preset.isEnabled {
                s.rewind = nil
            }
            bridge.setReplayPreset(sessionId: s.id, seconds: UInt32(preset.rawValue))
        }
    }

    public func setActiveFramePacing(_ mode: FramePacingMode) {
        defaultFramePacing = mode
        updateActiveSession { s in
            s.framePacing = mode
            bridge.setFramePacing(sessionId: s.id, mode: mode)
        }
    }

    public func toggleActiveRewind() {
        guard let idx = activeSessionIndex else { return }
        let sid = sessions[idx].id
        if sessions[idx].rewind != nil {
            sessions[idx].rewind = nil
            lastRewindLocalSeekAt.removeValue(forKey: sid)
            lastRewindSeekSentAt.removeValue(forKey: sid)
            bridge.exitRewind(sessionId: sid)
            return
        }
        if sessions[idx].syntheticBackdrop {
            sessions[idx].rewind = RewindState(
                durationSecs: Double(max(30, sessions[idx].replayPreset.rawValue)),
                behindLiveSecs: 14.2,
                playing: false,
                keyframeFractions: [0.05, 0.22, 0.41, 0.58, 0.76, 0.92]
            )
            return
        }
        if !sessions[idx].replayPreset.isEnabled {
            sessions[idx].replayPreset = .secs30
            bridge.setReplayPreset(sessionId: sid, seconds: 30)
        }
        tryEnterLiveRewind(sessionId: sid, remainingRetries: 2)
    }

    private func tryEnterLiveRewind(sessionId sid: UInt64, remainingRetries: Int) {
        guard let idx = sessions.firstIndex(where: { $0.id == sid }),
              sessions[idx].rewind == nil else { return }
        if bridge.enterRewind(sessionId: sid) {
            if let status = bridge.getReplayStatus(sessionId: sid) {
                applyReplayStatus(status, at: idx)
            } else {
                sessions[idx].rewind = RewindState(
                    durationSecs: max(0.1, Double(sessions[idx].replayPreset.rawValue)),
                    behindLiveSecs: 0.0,
                    playing: false,
                    keyframeFractions: []
                )
            }
            return
        }
        guard remainingRetries > 0 else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.55) { [weak self] in
            self?.tryEnterLiveRewind(sessionId: sid, remainingRetries: remainingRetries - 1)
        }
    }

    public func stepRewind(seconds delta: Double) {
        let now = Date()
        updateActiveSession { s in
            guard var rw = s.rewind else { return }
            rw.behindLiveSecs = max(0, min(rw.durationSecs, rw.behindLiveSecs - delta))
            s.rewind = rw
            lastRewindLocalSeekAt[s.id] = now
            lastRewindSeekSentAt[s.id] = now
            let posUs = UInt64(max(0.0, rw.durationSecs - rw.behindLiveSecs) * 1_000_000.0)
            bridge.rewindSeek(sessionId: s.id, positionUs: posUs)
        }
    }

    public func seekRewind(fraction: Double, commit: Bool = false) {
        let clamped = max(0.0, min(1.0, fraction))
        let now = Date()
        updateActiveSession { s in
            guard var rw = s.rewind else { return }
            rw.behindLiveSecs = max(0, rw.durationSecs * (1.0 - clamped))
            s.rewind = rw
            lastRewindLocalSeekAt[s.id] = now
            let lastSent = lastRewindSeekSentAt[s.id] ?? .distantPast
            if commit || now.timeIntervalSince(lastSent) >= 0.033 {
                lastRewindSeekSentAt[s.id] = now
                let posUs = UInt64(max(0.0, rw.durationSecs - rw.behindLiveSecs) * 1_000_000.0)
                bridge.rewindSeek(sessionId: s.id, positionUs: posUs)
            }
        }
    }

    public func toggleRewindPlaying() {
        updateActiveSession { s in
            guard var rw = s.rewind else { return }
            rw.playing.toggle()
            s.rewind = rw
            bridge.rewindSetPlaying(sessionId: s.id, playing: rw.playing)
        }
    }

    public func saveActiveReplayClip() {
        updateActiveSession { s in
            bridge.saveReplayClip(sessionId: s.id)
            if s.syntheticBackdrop {
                let secs = max(30, s.replayPreset.rawValue)
                s.savedClipToast = SavedClipToast(
                    fileName: "Remote.rs-Replay-20261130-142500.mp4",
                    fullPath: "\(NSHomeDirectory())/Movies/Remote.rs/Remote.rs-Replay-20261130-142500.mp4",
                    durationSecs: secs,
                    sizeBytes: 44_879_052
                )
            }
        }
    }

    public func respondToApproval(requestId: String, approved: Bool, viewOnly: Bool) {
        bridge.respondApproval(requestId: requestId, approved: approved, viewOnly: viewOnly)
        pendingApprovals.removeAll { $0.requestId == requestId }
    }

    public func wakeOfflineDevice(_ device: DeviceRecord) {
        if isLiveBootstrapped {
            wolBusyDeviceId = device.deviceId
            if bridge.wakeDevice(deviceId: device.deviceId) == nil {
                wolBusyDeviceId = nil
                wolFeedback = (device.deviceId, "Failed to send Wake-on-LAN request.", true)
            }
        } else {
            let mac = device.macAddress ?? "AA:BB:CC:DD:EE:42"
            wolFeedback = (device.deviceId, strings.fmtWolSent(mac), false)
        }
    }

    public func toggleShare() {
        if !isLiveBootstrapped {
            share.isSharing.toggle()
            onHostSharingChanged?(share.isSharing)
            return
        }
        if share.isSharing {
            bridge.stopHost()
            syncHostFromEngine()
        } else {
            let portNum = UInt16(share.port.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 47821
            let ip = share.selectedIp.trimmingCharacters(in: .whitespacesAndNewlines)
            let bind = ip.isEmpty ? "0.0.0.0:\(portNum)" : "\(ip):\(portNum)"
            let cfg: [String: Any] = [
                "bind": bind,
                "display": share.selectedDisplayId,
                "view_only": share.viewOnly,
                "control_mode": share.controlMode == .singleController ? "single_controller" : "collaborative",
                "privacy_screen": share.privacyScreen,
            ]
            if case .failure(let err) = bridge.startHost(config: cfg) {
                statusBanner = (err.localizedDescription, true)
            } else {
                syncHostFromEngine()
            }
        }
    }

    public func rotateSharingPairingCode() {
        if !isLiveBootstrapped {
            let suffix = String(format: "%04X", Int.random(in: 0x1000...0xFFFF))
            share.invitationCode = "FXTR-MASK-\(suffix)"
            return
        }
        bridge.rotatePairingCode()
        syncHostFromEngine()
    }

    // MARK: - Pairing QR Code

    public static let supportedQrImageTypes: [UTType] = [.png, .jpeg, .webP, .bmp]

    private static func isSupportedQrImageURL(_ url: URL) -> Bool {
        guard url.isFileURL else { return false }
        let ext = url.pathExtension.lowercased()
        if ["png", "jpg", "jpeg", "webp", "bmp", "tiff", "tif", "heic"].contains(ext) {
            return true
        }
        if let type = try? url.resourceValues(forKeys: [.contentTypeKey]).contentType {
            return type.conforms(to: .image)
        }
        return false
    }

    public func copyPairingQrToClipboard(to pasteboard: NSPasteboard = .general) {
        guard let pngData = PairingQrCodec.generateQrPngData(
            address: share.invitationAddress,
            code: share.invitationCode,
            scale: 10
        ) else {
            statusBanner = (strings.qrDecodeInvalidUriError, true)
            return
        }
        pasteboard.clearContents()
        pasteboard.setData(pngData, forType: .png)
        statusBanner = (strings.qrCopied, false)
    }

    public func applyDecodedPairingQr(_ result: Result<(address: String, code: String), PairingQrError>) {
        // CRITICAL UX RULE: ONLY fill connectAddress / connectCode and show feedback; NEVER auto-connect.
        switch result {
        case .success(let parsed):
            connectAddress = parsed.address
            connectCode = parsed.code
            statusBanner = (strings.qrFilledFeedback, false)
        case .failure(let err):
            let message: String
            switch err {
            case .noQrCodeFound:
                message = strings.qrDecodeNotFoundError
            case .invalidUri:
                message = strings.qrDecodeInvalidUriError
            case .invalidImage:
                message = strings.qrDecodeInvalidImageError
            }
            statusBanner = (message, true)
        }
    }

    public func importPairingQr(from url: URL) {
        let accessed = url.startAccessingSecurityScopedResource()
        defer {
            if accessed {
                url.stopAccessingSecurityScopedResource()
            }
        }
        guard let data = try? Data(contentsOf: url) else {
            applyDecodedPairingQr(.failure(.invalidImage))
            return
        }
        applyDecodedPairingQr(PairingQrCodec.decodeQrData(data))
    }

    public func importPairingQr(data: Data) {
        applyDecodedPairingQr(PairingQrCodec.decodeQrData(data))
    }

    public func importPairingQr(image: NSImage) {
        applyDecodedPairingQr(PairingQrCodec.decodeQrImage(image))
    }

    public func pastePairingQrFromClipboard(from pasteboard: NSPasteboard = .general) {
        let fileOptions: [NSPasteboard.ReadingOptionKey: Any] = [.urlReadingFileURLsOnly: true]
        let fileUrls = (pasteboard.readObjects(forClasses: [NSURL.self], options: fileOptions) as? [URL]) ?? []

        // Check image file URLs first (Finder puts an icon TIFF alongside file URLs).
        if let imageFileUrl = fileUrls.first(where: { Self.isSupportedQrImageURL($0) }) {
            importPairingQr(from: imageFileUrl)
            return
        }

        // Check raw image data on pasteboard.
        let imageTypes: [NSPasteboard.PasteboardType] = [
            .png,
            NSPasteboard.PasteboardType("public.jpeg"),
            NSPasteboard.PasteboardType("org.webmproject.webp"),
            NSPasteboard.PasteboardType("com.microsoft.bmp"),
            .tiff,
        ]
        for type in imageTypes {
            if let data = pasteboard.data(forType: type), !data.isEmpty {
                applyDecodedPairingQr(PairingQrCodec.decodeQrData(data))
                return
            }
        }
        if let nsImage = NSImage(pasteboard: pasteboard) {
            applyDecodedPairingQr(PairingQrCodec.decodeQrImage(nsImage))
            return
        }

        // Check remoters:// URI text on pasteboard.
        if let text = pasteboard.string(forType: .string) {
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            if let parsed = PairingQrCodec.parseUri(trimmed) {
                applyDecodedPairingQr(.success(parsed))
                return
            }
            if trimmed.lowercased().hasPrefix("remoters://") {
                applyDecodedPairingQr(.failure(.invalidUri))
                return
            }
        }

        // Fallback: try any file URL on the pasteboard as image bytes.
        if let fallbackUrl = fileUrls.first {
            importPairingQr(from: fallbackUrl)
            return
        }

        statusBanner = (strings.qrPasteEmptyError, true)
    }

    public func uploadPairingQrImageWithPanel() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = Self.supportedQrImageTypes
        panel.begin { [weak self] response in
            guard response == .OK, let url = panel.url else { return }
            Task { @MainActor [weak self] in
                self?.importPairingQr(from: url)
            }
        }
    }

    public func applyFixture(scene: String) {
        FixtureFactory.apply(scene: scene, to: self)
    }

    // MARK: - Device Preview Cache & Live Refresh

    public nonisolated static func sanitizePreviewKey(_ key: String) -> String {
        let mapped = String(key.map { ch in
            (ch.isASCII && (ch.isLetter || ch.isNumber)) || ch == "-" || ch == "_" || ch == "." ? ch : "_"
        })
        return mapped.isEmpty ? "device" : mapped
    }

    private var previewsDirectoryURL: URL {
        let base: URL
        if !configDirPath.isEmpty {
            base = URL(fileURLWithPath: configDirPath, isDirectory: true)
        } else if let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first {
            base = appSupport.appendingPathComponent("remoters", isDirectory: true)
        } else {
            base = URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Library/Application Support/remoters", isDirectory: true)
        }
        return base.appendingPathComponent("previews", isDirectory: true)
    }

    public func previewImage(forDeviceId deviceId: String, hostAddress: String?) -> NSImage? {
        if let img = devicePreviews[deviceId] {
            return img
        }
        if let hostAddress, !hostAddress.isEmpty, let img = devicePreviews[hostAddress] {
            return img
        }
        return nil
    }

    @discardableResult
    public func loadCachedPreviewFromDisk(key: String, hostAddress: String? = nil) -> NSImage? {
        if let existing = devicePreviews[key] {
            return existing
        }
        let dir = previewsDirectoryURL
        let fm = FileManager.default
        var candidateURLs: [URL] = [
            dir.appendingPathComponent("\(Self.sanitizePreviewKey(key)).png"),
        ]
        if let addr = hostAddress?.trimmingCharacters(in: .whitespacesAndNewlines), !addr.isEmpty {
            let safeAddr = Self.sanitizePreviewKey(addr)
            candidateURLs.append(dir.appendingPathComponent("\(safeAddr).png"))
            if let files = try? fm.contentsOfDirectory(
                at: dir,
                includingPropertiesForKeys: [.contentModificationDateKey],
                options: [.skipsHiddenFiles]
            ) {
                let prefix = "\(safeAddr)_"
                let matching = files
                    .filter { $0.lastPathComponent.hasPrefix(prefix) && $0.pathExtension.lowercased() == "png" }
                    .sorted { a, b in
                        let da = (try? a.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                        let db = (try? b.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                        return da > db
                    }
                candidateURLs.append(contentsOf: matching)
            }
        }
        for url in candidateURLs {
            if let data = try? Data(contentsOf: url), let img = NSImage(data: data) {
                devicePreviews[key] = img
                if let addr = hostAddress, !addr.isEmpty {
                    devicePreviews[addr] = img
                }
                return img
            }
        }
        return nil
    }

    public func ensurePreview(
        key: String,
        hostAddress: String?,
        pairingCode: String?,
        force: Bool = false
    ) {
        _ = loadCachedPreviewFromDisk(key: key, hostAddress: hostAddress)

        guard let rawAddr = hostAddress?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawAddr.isEmpty,
              let code = pairingCode?.trimmingCharacters(in: .whitespacesAndNewlines),
              !code.isEmpty,
              !code.contains("•"),
              let url = Self.previewEndpointURL(fromHostAddress: rawAddr) else {
            return
        }

        if previewLoadingKeys.contains(key) {
            return
        }
        let now = Date()
        if !force {
            if let updated = previewUpdatedAt[key], now.timeIntervalSince(updated) < 20.0 {
                return
            }
            if let attempt = previewLastAttempt[key], now.timeIntervalSince(attempt) < 5.0 {
                return
            }
        }

        previewLoadingKeys.insert(key)
        previewLastAttempt[key] = now
        let previewsDir = previewsDirectoryURL
        let weakSelf = WeakStoreRef(self)

        Task.detached(priority: .utility) {
            let pngData = await Self.fetchHostPreviewPNG(url: url, pairingCode: code)
            await MainActor.run {
                guard let store = weakSelf.value else { return }
                store.previewLoadingKeys.remove(key)
                guard let pngData, let img = NSImage(data: pngData) else { return }
                store.devicePreviews[key] = img
                store.devicePreviews[rawAddr] = img
                store.previewUpdatedAt[key] = Date()
                Self.savePreviewBytes(pngData, key: key, hostAddress: rawAddr, dir: previewsDir)
            }
        }
    }

    private nonisolated static func previewEndpointURL(fromHostAddress rawAddr: String) -> URL? {
        guard let colonIdx = rawAddr.lastIndex(of: ":") else { return nil }
        let host = String(rawAddr[..<colonIdx]).trimmingCharacters(in: .whitespacesAndNewlines)
        let portStr = String(rawAddr[rawAddr.index(after: colonIdx)...])
        guard !host.isEmpty, let quicPort = UInt16(portStr), quicPort < UInt16.max else {
            return nil
        }
        var comps = URLComponents()
        comps.scheme = "http"
        comps.host = host
        comps.port = Int(quicPort) + 1
        comps.path = "/api/preview"
        return comps.url
    }

    private nonisolated static func fetchHostPreviewPNG(url: URL, pairingCode: String) async -> Data? {
        guard let body = try? JSONSerialization.data(withJSONObject: ["code": pairingCode]) else {
            return nil
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = body
        req.timeoutInterval = 3.5

        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 3.5
        cfg.timeoutIntervalForResource = 3.5
        let session = URLSession(configuration: cfg)
        defer { session.finishTasksAndInvalidate() }

        guard let (data, resp) = try? await session.data(for: req),
              let httpResp = resp as? HTTPURLResponse,
              httpResp.statusCode == 200,
              !data.isEmpty,
              data.count <= 8 * 1024 * 1024 else {
            return nil
        }
        return data
    }

    private nonisolated static func savePreviewBytes(_ data: Data, key: String, hostAddress: String, dir: URL) {
        let fm = FileManager.default
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        for targetKey in [key, hostAddress] where !targetKey.isEmpty {
            let dest = dir.appendingPathComponent("\(sanitizePreviewKey(targetKey)).png")
            let tmp = dir.appendingPathComponent("\(sanitizePreviewKey(targetKey)).png.tmp.\(ProcessInfo.processInfo.processIdentifier)")
            do {
                try data.write(to: tmp, options: .atomic)
                try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tmp.path)
                if fm.fileExists(atPath: dest.path) {
                    _ = try? fm.replaceItemAt(dest, withItemAt: tmp)
                } else {
                    try fm.moveItem(at: tmp, to: dest)
                }
            } catch {
                try? fm.removeItem(at: tmp)
            }
        }
    }

    // MARK: - Live JSON Sync Helpers

    private func loadSettingsFromEngine() {
        guard let json = bridge.getSettingsJSON(), let dict = parseJSONDict(json) else { return }
        if let dir = dict["config_dir"] as? String, !dir.isEmpty {
            configDirPath = dir
        }
        if let loc = dict["locale"] as? String {
            locale = AppLocale.parse(loc)
        }
        if let themeStr = dict["theme"] as? String {
            switch themeStr.lowercased() {
            case "light": themePreference = .light
            case "dark": themePreference = .dark
            default: themePreference = .system
            }
            NSApp?.appearance = themePreference.nsAppearance
        }
        if let pacing = dict["frame_pacing"] as? String {
            defaultFramePacing = pacing == "balanced" ? .balanced : .lowestLatency
        }
        if let codec = dict["codec_preference"] as? String {
            defaultCodec = CodecPreference(rawValue: codec) ?? .auto
        }
        if let hdr = dict["hdr_enabled"] as? Bool {
            defaultHdrEnabled = hdr
        }
        if let fps = dict["fps_cap"] as? NSNumber {
            defaultMaxFps = fps.intValue
        }
        if let bps = dict["bitrate_mbps"] as? NSNumber {
            defaultBitrateMbps = bps.intValue
        }
    }

    private func loadLocalNetworkAndDisplaysFromEngine() {
        if let json = bridge.getLocalAddressesJSON(), let arr = parseJSONArray(json) {
            let ips = arr.compactMap { $0["ip"] as? String }.filter { !$0.isEmpty }
            if !ips.isEmpty {
                share.availableIps = ips
                if !ips.contains(share.selectedIp) {
                    share.selectedIp = ips[0]
                }
            }
        }
        if let json = bridge.getLocalDisplaysJSON(), let arr = parseJSONArray(json) {
            let displays = arr.compactMap { parseHostDisplay($0) }
            if !displays.isEmpty {
                share.availableDisplays = displays
                if !displays.contains(where: { $0.id == share.selectedDisplayId }) {
                    share.selectedDisplayId = displays.first(where: { $0.id == "main" })?.id
                        ?? displays[0].id
                }
            }
        }
    }

    private func syncAccountFromEngine() {
        guard let json = bridge.getAccountStateJSON(), let dict = parseJSONDict(json) else { return }
        let serverUrl = (dict["server_url"] as? String) ?? ""
        if !serverUrl.isEmpty, authServerUrl.isEmpty {
            authServerUrl = serverUrl
        }
        if let localId = dict["local_device_id"] as? String {
            localDeviceId = localId
        }
        let signedIn = (dict["signed_in"] as? Bool) ?? false
        if signedIn, let u = dict["user"] as? [String: Any] {
            let uid = (u["id"] as? String) ?? ""
            let uname = (u["username"] as? String) ?? ""
            let dname = u["display_name"] as? String
            let totp = (u["totp_enabled"] as? Bool) ?? false
            user = AccountUser(
                id: uid,
                username: uname,
                displayName: dname,
                totpEnabled: totp,
                serverUrl: serverUrl
            )
            if let devArr = dict["devices"] as? [[String: Any]] {
                applyDevicesArray(devArr)
            }
        } else {
            user = nil
            devices = []
        }
    }

    private func syncDiscoveryFromEngine() {
        guard let json = bridge.getDiscoveryHostsJSON(), let arr = parseJSONArray(json) else { return }
        applyNearbyArray(arr)
    }

    private func syncHostFromEngine() {
        guard let json = bridge.getHostStateJSON(), let dict = parseJSONDict(json) else { return }
        let prevSharing = share.isSharing
        share.isSharing = (dict["sharing"] as? Bool) ?? false
        if share.isSharing != prevSharing {
            onHostSharingChanged?(share.isSharing)
        }
        share.serviceManaged = (dict["managed_by_service"] as? Bool) ?? false
        let running = (dict["service_running"] as? Bool) ?? false
        let installed = (dict["service_installed"] as? Bool) ?? false
        share.serviceStatus = running ? .running : (installed ? .installedStopped : .notInstalled)
        if let code = dict["pairing_code"] as? String, !code.isEmpty {
            share.invitationCode = code
        } else if !share.isSharing {
            share.invitationCode = ""
        }
        if let bind = dict["bind_addr"] as? String, !bind.isEmpty {
            share.invitationAddress = bind
        }
        share.viewOnly = (dict["view_only"] as? Bool) ?? share.viewOnly
        share.privacyScreen = (dict["privacy_screen"] as? Bool) ?? share.privacyScreen
        if let mode = dict["control_mode"] as? String {
            share.controlMode = mode == "single" ? .singleController : .collaborative
        }
        if let peers = dict["peers"] as? [[String: Any]] {
            share.connectedViewers = peers.count
        }
        if let approvals = dict["pending_approvals"] as? [[String: Any]] {
            let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
            pendingApprovals = approvals.compactMap { raw in
                guard let reqId = raw["request_id"] as? String,
                      let requester = raw["requester"] as? String else { return nil }
                let sourceIp = (raw["source_ip"] as? String) ?? ""
                let viewOnly = (raw["requested_view_only"] as? Bool) ?? false
                let expMs = (raw["expires_at_unix_ms"] as? NSNumber)?.uint64Value ?? nowMs
                let remSecs = expMs > nowMs ? Int((expMs - nowMs) / 1000) : 0
                return PendingApprovalRequest(
                    requestId: reqId,
                    requester: requester,
                    sourceIp: sourceIp,
                    requestedViewOnly: viewOnly,
                    remainingSecs: remSecs,
                    totalSecs: 30
                )
            }
        }
    }

    private func applyDevicesArray(_ arr: [[String: Any]]) {
        devices = arr.compactMap { raw in
            guard let devId = raw["device_id"] as? String,
                  let name = raw["name"] as? String else { return nil }
            let platform = (raw["platform"] as? String) ?? "unknown"
            let hostAddr = raw["host_address"] as? String
            let code = raw["pairing_code"] as? String
            let sharing = (raw["sharing"] as? Bool) ?? false
            let viewOnly = (raw["view_only"] as? Bool) ?? false
            let label = (raw["display_label"] as? String) ?? ""
            let online = (raw["online"] as? Bool) ?? false
            let group = raw["group_name"] as? String
            let accessRole = (raw["access_role"] as? String) ?? "owner"
            let ownerUser = raw["owner_username"] as? String
            let ownerName = accessRole == "shared" ? (ownerUser ?? "Shared") : nil
            let mac = raw["mac_address"] as? String
            let metrics = raw["metrics"] as? [String: Any]
            let encoder = metrics?["encoder"] as? String
            let relayAvail = (raw["relay_available"] as? Bool) ?? false
            return DeviceRecord(
                deviceId: devId,
                name: name,
                platform: platform,
                hostAddress: hostAddr,
                pairingCode: code,
                sharing: sharing,
                viewOnly: viewOnly,
                displayLabel: label,
                online: online,
                groupName: group,
                ownerName: ownerName,
                macAddress: mac,
                encoderHint: encoder,
                isThisDevice: !localDeviceId.isEmpty && devId == localDeviceId,
                relayAvailable: relayAvail
            )
        }
    }

    private func applyNearbyArray(_ arr: [[String: Any]]) {
        nearbyHosts = arr.compactMap { raw in
            guard let addr = raw["address"] as? String,
                  let hostName = raw["host_name"] as? String else { return nil }
            return NearbyHost(
                hostName: hostName,
                platform: (raw["platform"] as? String) ?? "unknown",
                address: addr,
                displayLabel: (raw["display_label"] as? String) ?? "",
                viewOnly: (raw["view_only"] as? Bool) ?? false
            )
        }
    }

    private func applySessionStateDict(_ dict: [String: Any], at idx: Int) {
        if let statusStr = dict["status"] as? String {
            switch statusStr {
            case "live":
                sessions[idx].status = .live
                sessions[idx].reconnecting = nil
                sessions[idx].errorMessage = nil
            case "reconnecting":
                sessions[idx].status = .reconnecting
            case "closed":
                sessions[idx].status = .closed
                sessions[idx].reconnecting = nil
            default:
                sessions[idx].status = .connecting
            }
        }
        if let canControl = dict["can_control"] as? Bool {
            sessions[idx].canControl = canControl
        }
        if let osStr = dict["host_os"] as? String, let parsed = HostOS(rawValue: osStr) {
            sessions[idx].hostOs = parsed
        }
        if let muted = dict["audio_muted"] as? Bool {
            sessions[idx].audioMuted = muted
        }
        if let mic = dict["mic_enabled"] as? Bool {
            sessions[idx].micEnabled = mic
        }
        if let privacy = dict["remote_privacy"] as? Bool {
            sessions[idx].remotePrivacyScreen = privacy
        }
        if let staticRgb = dict["static_rgb_enabled"] as? Bool {
            sessions[idx].staticFullColorEnabled = staticRgb
        }
        if let err = dict["error"] as? String, !err.isEmpty {
            sessions[idx].errorMessage = err
        }
    }

    private func applyTelemetryDict(_ dict: [String: Any], at idx: Int) {
        var t = sessions[idx].telemetry
        if let w = (dict["width"] as? NSNumber)?.intValue, w > 0 { t.width = w }
        if let h = (dict["height"] as? NSNumber)?.intValue, h > 0 { t.height = h }
        if let tfps = (dict["target_fps"] as? NSNumber)?.intValue { t.targetFps = tfps }
        if let codec = dict["codec"] as? String, !codec.isEmpty { t.codec = codec }
        if let hdr = dict["hdr"] as? Bool { t.hdr = hdr }
        if let fps = (dict["fps"] as? NSNumber)?.doubleValue { t.fps = fps }
        if let bps = (dict["video_bps"] as? NSNumber)?.doubleValue { t.videoBps = bps }
        if let rx = (dict["net_rx_bytes_per_sec"] as? NSNumber)?.doubleValue { t.netRxBytesPerSec = rx }
        if let tx = (dict["net_tx_bytes_per_sec"] as? NSNumber)?.doubleValue { t.netTxBytesPerSec = tx }
        if let rtt = (dict["rtt_ms"] as? NSNumber)?.doubleValue { t.rttMs = rtt }
        if let rtt95 = (dict["rtt_p95_ms"] as? NSNumber)?.doubleValue { t.rttP95Ms = rtt95 }
        if let enc = (dict["encode_ms"] as? NSNumber)?.doubleValue { t.encodeMs = enc }
        if let enc95 = (dict["encode_p95_ms"] as? NSNumber)?.doubleValue { t.encodeP95Ms = enc95 }
        if let dec = (dict["decode_ms"] as? NSNumber)?.doubleValue { t.decodeMs = dec }
        if let dec95 = (dict["decode_p95_ms"] as? NSNumber)?.doubleValue { t.decodeP95Ms = dec95 }
        if let q = (dict["queue_ms"] as? NSNumber)?.doubleValue { t.queueMs = q }
        if let q95 = (dict["queue_p95_ms"] as? NSNumber)?.doubleValue { t.queueP95Ms = q95 }
        if let e2e = (dict["e2e_ms"] as? NSNumber)?.doubleValue { t.e2eMs = e2e }
        if let e2e95 = (dict["e2e_p95_ms"] as? NSNumber)?.doubleValue { t.e2eP95Ms = e2e95 }
        if let jit = (dict["jitter_ms"] as? NSNumber)?.doubleValue { t.jitterMs = jit }
        if let lost = (dict["lost_packets"] as? NSNumber)?.intValue { t.lostPackets = lost }
        if let drops = (dict["dropped_frames"] as? NSNumber)?.intValue { t.droppedFrames = drops }
        if let p95 = (dict["present_interval_p95_ms"] as? NSNumber)?.doubleValue { t.presentIntervalP95Ms = p95 }
        if let pmax = (dict["present_interval_max_ms"] as? NSNumber)?.doubleValue { t.presentIntervalMaxMs = pmax }
        if let stutters = (dict["present_stutters"] as? NSNumber)?.intValue { t.presentStutters = stutters }
        if let overwrites = (dict["mailbox_overwrites"] as? NSNumber)?.intValue { t.mailboxOverwrites = overwrites }
        sessions[idx].telemetry = t
    }

    public func updateSessionCadence(sessionId: UInt64, stats: PresentCadenceStats) {
        guard let idx = sessions.firstIndex(where: { $0.id == sessionId }),
              sessions[idx].statsHudPinned else { return }
        sessions[idx].telemetry.cadence = stats
    }

    public func resetSessionCadence(sessionId: UInt64) {
        guard let idx = sessions.firstIndex(where: { $0.id == sessionId }) else { return }
        sessions[idx].cadenceResetToken &+= 1
        sessions[idx].telemetry.cadence = PresentCadenceStats()
    }

    public func formatDiagnosticsReport(for tab: SessionTabState) -> String {
        let t = tab.telemetry
        let c = t.cadence
        return """
        Remote.rs Precision Cadence Probe — \(tab.title) (\(tab.hostOs.rawValue))
        Stream: \(t.width)x\(t.height) @ \(String(format: "%.1f", t.fps))/\(t.targetFps) fps | \(t.codec)\(t.hdr ? " HDR10" : " SDR") | \(Formatters.bitrate(t.videoBps)) | pacing=\(tab.framePacing.rawValue)
        Network: RTT \(String(format: "%.2f", t.rttMs)) ms (p95 \(String(format: "%.2f", t.rttP95Ms)) ms) | jitter \(String(format: "%.2f", t.jitterMs)) ms | loss \(t.lostPackets)
        Pipeline: Encode \(String(format: "%.2f", t.encodeMs)) (p95 \(String(format: "%.2f", t.encodeP95Ms))) ms | Decode \(String(format: "%.2f", t.decodeMs)) (p95 \(String(format: "%.2f", t.decodeP95Ms))) ms | Queue \(String(format: "%.2f", t.queueMs)) (p95 \(String(format: "%.2f", t.queueP95Ms))) ms | E2E \(String(format: "%.2f", t.e2eMs)) (p95 \(String(format: "%.2f", t.e2eP95Ms))) ms
        Engine Decode: pres_p95 \(String(format: "%.2f", t.presentIntervalP95Ms)) ms | pres_max \(String(format: "%.2f", t.presentIntervalMaxMs)) ms | stutters \(t.presentStutters) | drops \(t.droppedFrames) | mailbox_overwrites \(t.mailboxOverwrites)
        AVSB Enqueue (n=\(c.sampleCount)): \(String(format: "%.1f", c.presentedFps)) fps | p50 \(String(format: "%.2f", c.p50Ms)) | p95 \(String(format: "%.2f", c.p95Ms)) | p99 \(String(format: "%.2f", c.p99Ms)) | max \(String(format: "%.2f", c.maxMs)) ms | enqueue_p95 \(String(format: "%.0f", c.enqueueCostP95Us)) us
        Histogram: <10ms=\(c.bucketUnder10) | 10-14ms=\(c.bucket10to14) | 14-22ms=\(c.bucket14to22) | >22ms=\(c.bucketOver22) | hitches(>14/>22)=\(c.stutter14Ms)/\(c.stutter22Ms) | skips=\(c.mailboxSkips)
        ProMotion CADisplayLink: \(String(format: "%.1f", c.displayHz)) / \(c.displayMaxHz) Hz | vsync_p95 \(String(format: "%.2f", c.vsyncP95Ms)) ms | vsync_max \(String(format: "%.2f", c.vsyncMaxMs)) ms
        """
    }

    public func copySessionDiagnostics(sessionId: UInt64) {
        guard let tab = sessions.first(where: { $0.id == sessionId }) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(formatDiagnosticsReport(for: tab), forType: .string)
    }

    private func applyCoherenceSnapshot(_ dict: [String: Any], at idx: Int) {
        sessions[idx].coherence = CoherenceState.fromSnapshotDict(
            dict,
            fallbackWidth: sessions[idx].telemetry.width,
            fallbackHeight: sessions[idx].telemetry.height,
            existing: sessions[idx].coherence
        )
    }

    public func applyReplayStatus(_ dict: [String: Any], at idx: Int) {
        let presetSecs = (dict["preset_secs"] as? NSNumber)?.intValue ?? 0
        sessions[idx].replayPreset = ReplayDurationPreset(rawValue: presetSecs) ?? .off
        let rewindActive = (dict["rewind_active"] as? Bool) ?? false
        if rewindActive {
            let sid = sessions[idx].id
            let bufferedMs = (dict["buffered_ms"] as? NSNumber)?.doubleValue ?? 0.0
            let rewindDurUs = (dict["rewind_duration_us"] as? NSNumber)?.doubleValue ?? 0.0
            let durationUs = rewindDurUs > 0
                ? rewindDurUs
                : (bufferedMs > 0 ? bufferedMs * 1000.0 : Double(max(1, presetSecs)) * 1_000_000.0)
            let posUs = (dict["rewind_position_us"] as? NSNumber)?.doubleValue ?? durationUs
            let durationSecs = max(0.1, durationUs / 1_000_000.0)
            let playing = (dict["rewind_playing"] as? Bool) ?? false
            let keyframeFractions = (dict["keyframe_fractions"] as? [NSNumber])?
                .map { max(0.0, min(1.0, $0.doubleValue)) }
                ?? sessions[idx].rewind?.keyframeFractions
                ?? []

            let keepLocalPosition = lastRewindLocalSeekAt[sid].map { Date().timeIntervalSince($0) < 0.25 } ?? false
            let behindSecs: Double
            if keepLocalPosition, let existing = sessions[idx].rewind {
                behindSecs = max(0.0, min(durationSecs, existing.behindLiveSecs))
            } else {
                behindSecs = max(0.0, min(durationSecs, (durationUs - posUs) / 1_000_000.0))
            }
            sessions[idx].rewind = RewindState(
                durationSecs: durationSecs,
                behindLiveSecs: behindSecs,
                playing: playing,
                keyframeFractions: keyframeFractions
            )
        } else {
            sessions[idx].rewind = nil
        }
    }

    private func parseHostDisplay(_ raw: [String: Any]) -> HostDisplayInfo? {
        guard let id = raw["id"] as? String else { return nil }
        let label = (raw["label"] as? String) ?? (raw["name"] as? String) ?? id
        let w = (raw["width"] as? NSNumber)?.intValue ?? 1920
        let h = (raw["height"] as? NSNumber)?.intValue ?? 1080
        let isVirtual = (raw["is_virtual"] as? Bool) ?? false
        return HostDisplayInfo(id: id, label: label, width: w, height: h, isVirtual: isVirtual)
    }

    private func parseJSONDict(_ json: String) -> [String: Any]? {
        guard let data = json.data(using: .utf8) else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    private func parseJSONArray(_ json: String) -> [[String: Any]]? {
        guard let data = json.data(using: .utf8) else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [[String: Any]]
    }
}

private final class WeakStoreRef: @unchecked Sendable {
    weak var value: AppStore?
    init(_ value: AppStore) { self.value = value }
}
