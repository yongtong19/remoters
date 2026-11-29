import AppKit
import CRemotersDesktop
import Foundation
import Observation

@MainActor
@Observable
public final class AppStore {
    public let bridge: EngineBridge

    // Global appearance & i18n
    public var locale: AppLocale = .en
    public var themePreference: ThemePreference = .system
    public var swapCmdCtrlForNonMac: Bool = true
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

    // Account, Devices & Nearby LAN
    public var user: AccountUser? = nil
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
    public var authServerUrl: String = "https://tower.example.invalid"
    public var authUsername: String = ""
    public var authDisplayName: String = ""
    public var authPassword: String = ""
    public var authTotpCode: String = ""
    public var authShowPassword: Bool = false

    // Host Share, KVM/Sidecar, Approvals, Updates
    public var share: ShareConfig = ShareConfig()
    public var kvmSidecar: KvmSidecarState = KvmSidecarState()
    public var pendingApprovals: [PendingApprovalRequest] = []
    public var updatePhase: UpdatePhase = .idle
    public var updatePopoverOpen: Bool = false
    public var statusBanner: (message: String, isError: Bool)? = nil

    @ObservationIgnored nonisolated(unsafe) private var wakeHandlerId: UUID?
    private var eventDrainScheduled = false
    private var nextLocalSessionId: UInt64 = 100
    @ObservationIgnored private var coherenceManagers: [UInt64: CoherenceWindowManager] = [:]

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

    public init(bridge: EngineBridge = EngineBridge()) {
        self.bridge = bridge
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

    private func scheduleEventDrain() {
        guard !eventDrainScheduled else { return }
        eventDrainScheduled = true
        let events = bridge.drainEvents()
        eventDrainScheduled = false
        for event in events {
            handleEngineEvent(event)
        }
    }

    private func handleEngineEvent(_ event: EngineEventPacket) {
        // Video frames (REMOTERS_EVENT_SESSION_VIDEO_FRAME_READY / REWIND_FRAME_READY)
        // are handled directly by VideoFramePresenter on .commonModes so SwiftUI never diffs on frames.
        if event.kind == UInt32(REMOTERS_EVENT_SESSION_VIDEO_FRAME_READY)
            || event.kind == UInt32(REMOTERS_EVENT_REPLAY_REWIND_FRAME_READY) {
            return
        }
        // State-level events (telemetry, approvals, coherence snapshots, etc.) update observable state here.
        switch event.kind {
        case UInt32(REMOTERS_EVENT_SESSION_PRIVACY_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }),
               let data = event.payloadJSON?.data(using: .utf8),
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let enabled = obj["enabled"] as? Bool {
                sessions[idx].remotePrivacyScreen = enabled
            }
        case UInt32(REMOTERS_EVENT_SESSION_MIC_STATUS_CHANGED):
            if let idx = sessions.firstIndex(where: { $0.id == event.sessionId }),
               let data = event.payloadJSON?.data(using: .utf8),
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let enabled = obj["enabled"] as? Bool {
                sessions[idx].micEnabled = enabled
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

    public func copyToClipboard(_ text: String, feedback: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        statusBanner = (feedback, false)
    }

    public func openNewSession(title: String, address: String, hostOs: HostOS = .macos) {
        let sid = bridge.openSession(params: [
            "address": address,
            "pairing_code": connectCode,
            "codec": defaultCodec.rawValue,
            "hdr": defaultHdrEnabled,
        ]) ?? {
            let id = nextLocalSessionId
            nextLocalSessionId += 1
            return id
        }()

        let tab = SessionTabState(
            id: sid,
            title: title.isEmpty ? address : title,
            hostAddress: address,
            hostOs: hostOs,
            status: .live,
            canControl: true,
            controlling: true,
            audioMuted: false,
            micEnabled: false,
            remotePrivacyScreen: false,
            fullscreen: false,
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
            hostDisplays: [
                HostDisplayInfo(id: "main", label: "Display 1", width: 2560, height: 1440, isVirtual: false),
                HostDisplayInfo(id: "virt-1", label: "Virtual Display", width: 2560, height: 1600, isVirtual: true),
            ],
            activeDisplayId: "main",
            telemetry: SessionTelemetry(),
            transferProgress: nil,
            largeClipboardPrompt: nil,
            replayPreset: .off,
            rewind: nil,
            savedClipToast: nil,
            coherence: nil,
            reconnecting: nil,
            syntheticBackdrop: true
        )
        sessions.append(tab)
        activeTab = .session(sid)
    }

    public func closeSession(_ sessionId: UInt64) {
        coherenceManagers[sessionId]?.teardownAll()
        coherenceManagers.removeValue(forKey: sessionId)
        bridge.closeSession(sessionId)
        sessions.removeAll { $0.id == sessionId }
        if case .session(let activeId) = activeTab, activeId == sessionId {
            activeTab = sessions.last.map { .session($0.id) } ?? .home
        }
    }

    public func updateActiveSession(_ mutate: (inout SessionTabState) -> Void) {
        guard let idx = activeSessionIndex else { return }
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
                s.coherence = FixtureFactory.makeCoherenceState(isFixtureStage: s.syntheticBackdrop)
                s.controlMenuOpen = false
                bridge.setCoherenceEnabled(sessionId: s.id, enabled: true)
            }
        }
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

    public func toggleActiveRewind() {
        updateActiveSession { s in
            if s.rewind != nil {
                s.rewind = nil
                bridge.exitRewind(sessionId: s.id)
            } else if s.replayPreset.isEnabled {
                s.rewind = RewindState(
                    durationSecs: Double(s.replayPreset.rawValue),
                    behindLiveSecs: 14.2,
                    playing: false,
                    keyframeFractions: [0.05, 0.22, 0.41, 0.58, 0.76, 0.92]
                )
                bridge.enterRewind(sessionId: s.id)
            }
        }
    }

    public func stepRewind(seconds delta: Double) {
        updateActiveSession { s in
            guard var rw = s.rewind else { return }
            rw.behindLiveSecs = max(0, min(rw.durationSecs, rw.behindLiveSecs - delta))
            s.rewind = rw
        }
    }

    public func saveActiveReplayClip() {
        updateActiveSession { s in
            bridge.saveReplayClip(sessionId: s.id)
            let secs = max(30, s.replayPreset.rawValue)
            s.savedClipToast = SavedClipToast(
                fileName: "Remote.rs-Replay-20261130-142500.mp4",
                fullPath: "\(NSHomeDirectory())/Movies/Remote.rs/Remote.rs-Replay-20261130-142500.mp4",
                durationSecs: secs,
                sizeBytes: 44_879_052
            )
        }
    }

    public func respondToApproval(requestId: String, approved: Bool, viewOnly: Bool) {
        bridge.respondApproval(requestId: requestId, approved: approved, viewOnly: viewOnly)
        pendingApprovals.removeAll { $0.requestId == requestId }
    }

    public func wakeOfflineDevice(_ device: DeviceRecord) {
        let mac = device.macAddress ?? "AA:BB:CC:DD:EE:42"
        wolFeedback = (device.deviceId, strings.fmtWolSent(mac), false)
    }

    public func toggleShare() {
        share.isSharing.toggle()
    }

    public func applyFixture(scene: String) {
        FixtureFactory.apply(scene: scene, to: self)
    }
}

private final class WeakStoreRef: @unchecked Sendable {
    weak var value: AppStore?
    init(_ value: AppStore) { self.value = value }
}
