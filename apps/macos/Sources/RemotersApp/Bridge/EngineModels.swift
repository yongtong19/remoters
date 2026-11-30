import Foundation

public enum HostOS: String, Codable, Sendable, Equatable {
    case unknown
    case macos
    case windows
    case linux
    case android
}

public enum ActiveTab: Equatable, Hashable, Sendable {
    case home
    case agents
    case session(UInt64)
}

public enum HomeSection: Equatable, Hashable, Sendable {
    case device(String)
    case nearby(String)
    case connect
    case share
    case kvmSidecar
    case auth
    case settings
}

public struct AccountUser: Codable, Equatable, Sendable {
    public var id: String
    public var username: String
    public var displayName: String?
    public var totpEnabled: Bool
    public var serverUrl: String

    public var label: String {
        let trimmed = displayName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? username : trimmed
    }
}

public struct DeviceRecord: Identifiable, Codable, Equatable, Sendable {
    public var id: String { deviceId }
    public var deviceId: String
    public var name: String
    public var platform: String
    public var hostAddress: String?
    public var pairingCode: String?
    public var sharing: Bool
    public var viewOnly: Bool
    public var displayLabel: String
    public var online: Bool
    public var groupName: String?
    public var ownerName: String?
    public var macAddress: String?
    public var encoderHint: String?
    public var isThisDevice: Bool
    public var relayAvailable: Bool
    public var irohEndpointId: String?
    public var irohRelayUrl: String?
    public var irohDirectAddrs: [String]

    public init(
        deviceId: String,
        name: String,
        platform: String,
        hostAddress: String?,
        pairingCode: String?,
        sharing: Bool,
        viewOnly: Bool,
        displayLabel: String,
        online: Bool,
        groupName: String?,
        ownerName: String?,
        macAddress: String?,
        encoderHint: String?,
        isThisDevice: Bool,
        relayAvailable: Bool = false,
        irohEndpointId: String? = nil,
        irohRelayUrl: String? = nil,
        irohDirectAddrs: [String] = []
    ) {
        self.deviceId = deviceId
        self.name = name
        self.platform = platform
        self.hostAddress = hostAddress
        self.pairingCode = pairingCode
        self.sharing = sharing
        self.viewOnly = viewOnly
        self.displayLabel = displayLabel
        self.online = online
        self.groupName = groupName
        self.ownerName = ownerName
        self.macAddress = macAddress
        self.encoderHint = encoderHint
        self.isThisDevice = isThisDevice
        self.relayAvailable = relayAvailable
        self.irohEndpointId = irohEndpointId
        self.irohRelayUrl = irohRelayUrl
        self.irohDirectAddrs = irohDirectAddrs
    }

    public var isShared: Bool {
        guard let owner = ownerName?.trimmingCharacters(in: .whitespacesAndNewlines) else {
            return false
        }
        return !owner.isEmpty
    }
}

public struct NearbyHost: Identifiable, Codable, Equatable, Sendable {
    public var id: String { address }
    public var hostName: String
    public var platform: String
    public var address: String
    public var displayLabel: String
    public var viewOnly: Bool
}

public enum HostControlMode: String, CaseIterable, Identifiable, Codable, Sendable {
    case collaborative
    case singleController

    public var id: String { rawValue }
}

public enum ServiceStatus: Equatable, Sendable {
    case notInstalled
    case installedStopped
    case running
}

public struct ShareConfig: Equatable, Sendable {
    public var selectedIp: String = "198.51.100.10"
    public var availableIps: [String] = ["198.51.100.10", "198.51.100.24"]
    public var port: String = "47821"
    public var selectedDisplayId: String = "main"
    public var availableDisplays: [HostDisplayInfo] = [
        HostDisplayInfo(id: "main", label: "Built-in Liquid Retina XDR", width: 3456, height: 2234, isVirtual: false),
        HostDisplayInfo(id: "virtual", label: "Virtual display (Adaptive)", width: 2560, height: 1440, isVirtual: true),
    ]
    public var virtualResolution: String = "Match viewer (adaptive)"
    public var viewOnly: Bool = false
    public var privacyScreen: Bool = false
    public var controlMode: HostControlMode = .collaborative
    public var isSharing: Bool = false
    public var invitationAddress: String = "198.51.100.10:47821"
    public var invitationCode: String = "FXTR-MASK-9410"
    public var revealCode: Bool = false
    public var connectedViewers: Int = 0
    public var serviceStatus: ServiceStatus = .running
    public var serviceManaged: Bool = true
}

public enum CodecPreference: String, CaseIterable, Identifiable, Codable, Sendable {
    case auto
    case av1
    case hevc
    case h264

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .auto: return "Auto"
        case .av1: return "AV1"
        case .hevc: return "HEVC"
        case .h264: return "H.264"
        }
    }
}

public enum FramePacingMode: String, CaseIterable, Identifiable, Codable, Sendable {
    case lowestLatency
    case balanced

    public var id: String { rawValue }
}

public enum ViewerResolutionOption: String, CaseIterable, Identifiable, Codable, Sendable {
    case matchLocal = "match"
    case fhd1080 = "1920x1080"
    case qhd1440 = "2560x1440"
    case wqxga1600 = "2560x1600"
    case uhd4k = "3840x2160"
    case hostDefault = "host"

    public var id: String { rawValue }

    public func label(_ s: L10nStrings) -> String {
        switch self {
        case .matchLocal: return s.matchThisDisplay
        case .fhd1080: return "1920 × 1080"
        case .qhd1440: return "2560 × 1440"
        case .wqxga1600: return "2560 × 1600"
        case .uhd4k: return "3840 × 2160 (4K)"
        case .hostDefault: return s.hostDefault
        }
    }
}

public struct RemoteCursorPayload: Equatable, Sendable {
    public let shape: String
    public let customWidth: Int?
    public let customHeight: Int?
    public let hotspotX: Int?
    public let hotspotY: Int?
    public let customRgbaBase64: String?

    public static let arrow = RemoteCursorPayload(shape: "arrow")

    public init(
        shape: String,
        customWidth: Int? = nil,
        customHeight: Int? = nil,
        hotspotX: Int? = nil,
        hotspotY: Int? = nil,
        customRgbaBase64: String? = nil
    ) {
        self.shape = shape
        self.customWidth = customWidth
        self.customHeight = customHeight
        self.hotspotX = hotspotX
        self.hotspotY = hotspotY
        self.customRgbaBase64 = customRgbaBase64
    }
}

public enum CursorMode: String, CaseIterable, Identifiable, Codable, Sendable {
    case local
    case hostNative

    public var id: String { rawValue }
}

public enum ReplayDurationPreset: Int, CaseIterable, Identifiable, Codable, Sendable {
    case off = 0
    case secs30 = 30
    case secs60 = 60
    case secs120 = 120

    public var id: Int { rawValue }
    public var isEnabled: Bool { self != .off }
}

public struct HostDisplayInfo: Identifiable, Codable, Equatable, Sendable {
    public var id: String
    public var label: String
    public var width: Int
    public var height: Int
    public var isVirtual: Bool
}

public struct PresentCadenceStats: Codable, Equatable, Sendable {
    public var presentedFps: Double = 0
    public var p50Ms: Double = 0
    public var p95Ms: Double = 0
    public var p99Ms: Double = 0
    public var maxMs: Double = 0
    public var bucketUnder10: Int = 0
    public var bucket10to14: Int = 0
    public var bucket14to22: Int = 0
    public var bucketOver22: Int = 0
    public var stutter14Ms: Int = 0
    public var stutter22Ms: Int = 0
    public var mailboxSkips: Int = 0
    public var enqueueCostP95Us: Double = 0
    public var displayHz: Double = 0
    public var displayMaxHz: Int = 0
    public var vsyncP95Ms: Double = 0
    public var vsyncMaxMs: Double = 0
    public var sampleCount: Int = 0

    public init(
        presentedFps: Double = 0,
        p50Ms: Double = 0,
        p95Ms: Double = 0,
        p99Ms: Double = 0,
        maxMs: Double = 0,
        bucketUnder10: Int = 0,
        bucket10to14: Int = 0,
        bucket14to22: Int = 0,
        bucketOver22: Int = 0,
        stutter14Ms: Int = 0,
        stutter22Ms: Int = 0,
        mailboxSkips: Int = 0,
        enqueueCostP95Us: Double = 0,
        displayHz: Double = 0,
        displayMaxHz: Int = 0,
        vsyncP95Ms: Double = 0,
        vsyncMaxMs: Double = 0,
        sampleCount: Int = 0
    ) {
        self.presentedFps = presentedFps
        self.p50Ms = p50Ms
        self.p95Ms = p95Ms
        self.p99Ms = p99Ms
        self.maxMs = maxMs
        self.bucketUnder10 = bucketUnder10
        self.bucket10to14 = bucket10to14
        self.bucket14to22 = bucket14to22
        self.bucketOver22 = bucketOver22
        self.stutter14Ms = stutter14Ms
        self.stutter22Ms = stutter22Ms
        self.mailboxSkips = mailboxSkips
        self.enqueueCostP95Us = enqueueCostP95Us
        self.displayHz = displayHz
        self.displayMaxHz = displayMaxHz
        self.vsyncP95Ms = vsyncP95Ms
        self.vsyncMaxMs = vsyncMaxMs
        self.sampleCount = sampleCount
    }
}

public struct SessionTelemetry: Codable, Equatable, Sendable {
    public var width: Int = 2560
    public var height: Int = 1440
    public var targetFps: Int = 120
    public var codec: String = "HEVC"
    public var hdr: Bool = false
    public var fps: Double = 59.8
    public var videoBps: Double = 28_400_000
    public var netRxBytesPerSec: Double = 3_550_000
    public var netTxBytesPerSec: Double = 48_000
    public var e2eMs: Double = 9.2
    public var e2eP95Ms: Double = 11.4
    public var encodeMs: Double = 2.8
    public var encodeP95Ms: Double = 3.4
    public var decodeMs: Double = 1.9
    public var decodeP95Ms: Double = 2.4
    public var queueMs: Double = 0.8
    public var queueP95Ms: Double = 1.2
    public var jitterMs: Double = 0.4
    public var rttMs: Double = 4.1
    public var rttP95Ms: Double = 4.6
    public var lostPackets: Int = 0
    public var droppedFrames: Int = 0
    public var presentIntervalP95Ms: Double = 9.1
    public var presentIntervalMaxMs: Double = 14.2
    public var presentStutters: Int = 0
    public var mailboxOverwrites: Int = 0
    public var connectedGamepads: Int = 0
    public var cadence: PresentCadenceStats = PresentCadenceStats()
}

public struct TransferProgress: Equatable, Sendable {
    public var transferId: UInt64
    public var fileName: String
    public var fileIndex: Int
    public var totalFiles: Int
    public var bytesSent: UInt64
    public var totalBytes: UInt64
    public var speedBytesPerSec: Double

    public var percent: Int {
        guard totalBytes > 0 else { return 0 }
        return min(100, Int((Double(bytesSent) / Double(totalBytes) * 100.0).rounded()))
    }
}

public struct LargeClipboardPrompt: Equatable, Sendable {
    public var fileCount: Int
    public var totalBytes: UInt64
}

public struct RewindState: Equatable, Sendable {
    public var durationSecs: Double
    public var behindLiveSecs: Double
    public var playing: Bool
    public var keyframeFractions: [Double]

    public var progressFraction: Double {
        guard durationSecs > 0 else { return 1.0 }
        return max(0.0, min(1.0, 1.0 - (behindLiveSecs / durationSecs)))
    }
}

public struct SavedClipToast: Equatable, Sendable {
    public var fileName: String
    public var fullPath: String
    public var durationSecs: Int
    public var sizeBytes: UInt64
}

public struct ReconnectingState: Equatable, Sendable {
    public var attempt: Int
    public var maxAttempts: Int
    public var lastError: String
    public var dialing: Bool
}

public struct CoherenceWindowRect: Codable, Equatable, Sendable {
    public var x: Int
    public var y: Int
    public var width: Int
    public var height: Int

    public init(x: Int, y: Int, width: Int, height: Int) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }

    public static func fromJSONDict(_ raw: [String: Any]) -> CoherenceWindowRect {
        CoherenceWindowRect(
            x: (raw["x"] as? NSNumber)?.intValue ?? 0,
            y: (raw["y"] as? NSNumber)?.intValue ?? 0,
            width: (raw["width"] as? NSNumber)?.intValue ?? 0,
            height: (raw["height"] as? NSNumber)?.intValue ?? 0
        )
    }
}

public enum CoherenceWindowState: String, Codable, Equatable, Sendable {
    case normal
    case minimized
    case maximized
}

public struct CoherenceWindowDescriptor: Identifiable, Codable, Equatable, Sendable {
    public var id: UInt64 { windowId }
    public var windowId: UInt64
    public var ownerId: UInt64?
    public var pid: UInt32
    public var title: String
    public var appName: String
    public var bounds: CoherenceWindowRect
    public var atlasRect: CoherenceWindowRect?
    public var zOrder: UInt32
    public var state: CoherenceWindowState
    public var isPopup: Bool
    public var isFocused: Bool

    public enum CodingKeys: String, CodingKey {
        case windowId = "window_id"
        case ownerId = "owner_id"
        case pid
        case title
        case appName = "app_name"
        case bounds
        case atlasRect = "atlas_rect"
        case zOrder = "z_order"
        case state
        case isPopup = "is_popup"
        case isFocused = "is_focused"
    }

    public init(
        windowId: UInt64,
        ownerId: UInt64?,
        pid: UInt32,
        title: String,
        appName: String,
        bounds: CoherenceWindowRect,
        atlasRect: CoherenceWindowRect? = nil,
        zOrder: UInt32,
        state: CoherenceWindowState,
        isPopup: Bool,
        isFocused: Bool
    ) {
        self.windowId = windowId
        self.ownerId = ownerId
        self.pid = pid
        self.title = title
        self.appName = appName
        self.bounds = bounds
        self.atlasRect = atlasRect
        self.zOrder = zOrder
        self.state = state
        self.isPopup = isPopup
        self.isFocused = isFocused
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.windowId = try c.decode(UInt64.self, forKey: .windowId)
        self.ownerId = try c.decodeIfPresent(UInt64.self, forKey: .ownerId)
        self.pid = try c.decodeIfPresent(UInt32.self, forKey: .pid) ?? 0
        self.title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        self.appName = try c.decodeIfPresent(String.self, forKey: .appName) ?? ""
        self.bounds = try c.decode(CoherenceWindowRect.self, forKey: .bounds)
        self.atlasRect = try c.decodeIfPresent(CoherenceWindowRect.self, forKey: .atlasRect)
        self.zOrder = try c.decodeIfPresent(UInt32.self, forKey: .zOrder) ?? 0
        self.state = try c.decodeIfPresent(CoherenceWindowState.self, forKey: .state) ?? .normal
        self.isPopup = try c.decodeIfPresent(Bool.self, forKey: .isPopup) ?? false
        self.isFocused = try c.decodeIfPresent(Bool.self, forKey: .isFocused) ?? false
    }

    public static func fromJSONDict(_ raw: [String: Any]) -> CoherenceWindowDescriptor? {
        guard let wid = (raw["window_id"] as? NSNumber)?.uint64Value,
              let boundsRaw = raw["bounds"] as? [String: Any] else {
            return nil
        }
        let stateStr = (raw["state"] as? String) ?? "normal"
        let atlasRect: CoherenceWindowRect? = (raw["atlas_rect"] as? [String: Any]).map {
            CoherenceWindowRect.fromJSONDict($0)
        }
        return CoherenceWindowDescriptor(
            windowId: wid,
            ownerId: (raw["owner_id"] as? NSNumber)?.uint64Value,
            pid: (raw["pid"] as? NSNumber)?.uint32Value ?? 0,
            title: (raw["title"] as? String) ?? "",
            appName: (raw["app_name"] as? String) ?? "",
            bounds: CoherenceWindowRect.fromJSONDict(boundsRaw),
            atlasRect: atlasRect,
            zOrder: (raw["z_order"] as? NSNumber)?.uint32Value ?? 0,
            state: CoherenceWindowState(rawValue: stateStr) ?? .normal,
            isPopup: (raw["is_popup"] as? Bool) ?? false,
            isFocused: (raw["is_focused"] as? Bool) ?? false
        )
    }
}

public struct CoherenceAppEntry: Identifiable, Codable, Equatable, Sendable {
    public var id: String
    public var name: String
    public var execHint: String

    public enum CodingKeys: String, CodingKey {
        case id
        case name
        case execHint = "exec_hint"
    }

    public init(id: String, name: String, execHint: String) {
        self.id = id
        self.name = name
        self.execHint = execHint
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.id = try c.decode(String.self, forKey: .id)
        self.name = try c.decode(String.self, forKey: .name)
        self.execHint = try c.decodeIfPresent(String.self, forKey: .execHint) ?? ""
    }

    public static func fromJSONDict(_ raw: [String: Any]) -> CoherenceAppEntry? {
        guard let id = raw["id"] as? String,
              let name = raw["name"] as? String else {
            return nil
        }
        return CoherenceAppEntry(
            id: id,
            name: name,
            execHint: (raw["exec_hint"] as? String) ?? ""
        )
    }
}

public struct CoherenceState: Codable, Equatable, Sendable {
    public var screenWidth: Int
    public var screenHeight: Int
    public var atlasWidth: Int?
    public var atlasHeight: Int?
    public var windows: [CoherenceWindowDescriptor]
    public var apps: [CoherenceAppEntry]
    public var launcherOpen: Bool
    public var isFixtureStage: Bool

    public enum CodingKeys: String, CodingKey {
        case screenWidth = "screen_width"
        case screenHeight = "screen_height"
        case atlasWidth = "atlas_width"
        case atlasHeight = "atlas_height"
        case windows
        case apps
    }

    public init(
        screenWidth: Int,
        screenHeight: Int,
        atlasWidth: Int? = nil,
        atlasHeight: Int? = nil,
        windows: [CoherenceWindowDescriptor],
        apps: [CoherenceAppEntry],
        launcherOpen: Bool,
        isFixtureStage: Bool
    ) {
        self.screenWidth = screenWidth
        self.screenHeight = screenHeight
        self.atlasWidth = atlasWidth
        self.atlasHeight = atlasHeight
        self.windows = windows
        self.apps = apps
        self.launcherOpen = launcherOpen
        self.isFixtureStage = isFixtureStage
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.screenWidth = try c.decodeIfPresent(Int.self, forKey: .screenWidth) ?? 0
        self.screenHeight = try c.decodeIfPresent(Int.self, forKey: .screenHeight) ?? 0
        let rawAw = try c.decodeIfPresent(Int.self, forKey: .atlasWidth)
        let rawAh = try c.decodeIfPresent(Int.self, forKey: .atlasHeight)
        self.atlasWidth = (rawAw ?? 0) > 0 ? rawAw : nil
        self.atlasHeight = (rawAh ?? 0) > 0 ? rawAh : nil
        self.windows = try c.decodeIfPresent([CoherenceWindowDescriptor].self, forKey: .windows) ?? []
        self.apps = try c.decodeIfPresent([CoherenceAppEntry].self, forKey: .apps) ?? []
        self.launcherOpen = false
        self.isFixtureStage = false
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(screenWidth, forKey: .screenWidth)
        try c.encode(screenHeight, forKey: .screenHeight)
        try c.encodeIfPresent(atlasWidth, forKey: .atlasWidth)
        try c.encodeIfPresent(atlasHeight, forKey: .atlasHeight)
        try c.encode(windows, forKey: .windows)
        try c.encode(apps, forKey: .apps)
    }

    /// Parses a `CoherenceSnapshotDto` JSON dictionary emitted by `remoters-desktop-engine`
    /// while preserving UI-local fields (`launcherOpen`) and backwards compatibility when
    /// `atlas_width`/`atlas_height`/`atlas_rect` are absent.
    public static func fromSnapshotDict(
        _ dict: [String: Any],
        fallbackWidth: Int,
        fallbackHeight: Int,
        existing: CoherenceState?
    ) -> CoherenceState? {
        let enabled = (dict["enabled"] as? Bool) ?? false
        guard enabled else { return nil }

        let rawSw = (dict["screen_width"] as? NSNumber)?.intValue ?? 0
        let rawSh = (dict["screen_height"] as? NSNumber)?.intValue ?? 0
        let sw = rawSw > 0 ? rawSw : (existing?.screenWidth ?? fallbackWidth)
        let sh = rawSh > 0 ? rawSh : (existing?.screenHeight ?? fallbackHeight)

        let rawAw = (dict["atlas_width"] as? NSNumber)?.intValue
        let rawAh = (dict["atlas_height"] as? NSNumber)?.intValue
        let hasWindowsUpdate = dict["windows"] != nil
        let aw: Int? = if let rawAw, rawAw > 0 {
            rawAw
        } else if hasWindowsUpdate {
            nil
        } else {
            existing?.atlasWidth
        }
        let ah: Int? = if let rawAh, rawAh > 0 {
            rawAh
        } else if hasWindowsUpdate {
            nil
        } else {
            existing?.atlasHeight
        }

        let windows: [CoherenceWindowDescriptor]
        if let winArr = dict["windows"] as? [[String: Any]] {
            windows = winArr.compactMap { CoherenceWindowDescriptor.fromJSONDict($0) }
        } else {
            windows = existing?.windows ?? []
        }

        let apps: [CoherenceAppEntry]
        if let appArr = dict["apps"] as? [[String: Any]] {
            apps = appArr.compactMap { CoherenceAppEntry.fromJSONDict($0) }
        } else {
            apps = existing?.apps ?? []
        }

        return CoherenceState(
            screenWidth: sw,
            screenHeight: sh,
            atlasWidth: aw,
            atlasHeight: ah,
            windows: windows,
            apps: apps,
            launcherOpen: existing?.launcherOpen ?? false,
            isFixtureStage: false
        )
    }
}

public enum SessionStatus: Equatable, Sendable {
    case connecting
    case live
    case reconnecting
    case closed
}

public enum MenuInset: Equatable, Sendable {
    case none
    case sessions
    case stats
    case displays
    case replay
    case quality
}

public struct SessionTabState: Identifiable, Equatable, Sendable {
    public var id: UInt64
    public var title: String
    public var hostAddress: String
    public var hostOs: HostOS
    public var status: SessionStatus
    public var canControl: Bool
    public var controlling: Bool
    public var audioMuted: Bool
    public var micEnabled: Bool
    public var remotePrivacyScreen: Bool
    public var fullscreen: Bool
    public var controlBarHidden: Bool
    public var controlMenuOpen: Bool
    public var activeInset: MenuInset
    public var statsHudPinned: Bool
    public var staticFullColorEnabled: Bool
    public var cursorMode: CursorMode
    public var resolution: ViewerResolutionOption
    public var maxFps: Int? // nil = Auto
    public var bitrateMbps: Int? // nil = Auto
    public var framePacing: FramePacingMode
    public var hostDisplays: [HostDisplayInfo]
    public var activeDisplayId: String?
    public var telemetry: SessionTelemetry
    public var transferProgress: TransferProgress?
    public var largeClipboardPrompt: LargeClipboardPrompt?
    public var replayPreset: ReplayDurationPreset
    public var rewind: RewindState?
    public var savedClipToast: SavedClipToast?
    public var coherence: CoherenceState?
    public var reconnecting: ReconnectingState?
    public var syntheticBackdrop: Bool
    public var errorMessage: String?
    public var deviceId: String? = nil
    public var cadenceResetToken: UInt64 = 0
    public var statsHudOffsetX: Double = 0
    public var statsHudOffsetY: Double = 0
    public var remoteCursor: RemoteCursorPayload = .arrow

    public init(
        id: UInt64,
        title: String,
        hostAddress: String,
        hostOs: HostOS,
        status: SessionStatus,
        canControl: Bool,
        controlling: Bool,
        audioMuted: Bool,
        micEnabled: Bool,
        remotePrivacyScreen: Bool,
        fullscreen: Bool,
        controlBarHidden: Bool,
        controlMenuOpen: Bool,
        activeInset: MenuInset,
        statsHudPinned: Bool,
        staticFullColorEnabled: Bool,
        cursorMode: CursorMode,
        resolution: ViewerResolutionOption,
        maxFps: Int?,
        bitrateMbps: Int?,
        framePacing: FramePacingMode,
        hostDisplays: [HostDisplayInfo],
        activeDisplayId: String?,
        telemetry: SessionTelemetry,
        transferProgress: TransferProgress?,
        largeClipboardPrompt: LargeClipboardPrompt?,
        replayPreset: ReplayDurationPreset,
        rewind: RewindState?,
        savedClipToast: SavedClipToast?,
        coherence: CoherenceState?,
        reconnecting: ReconnectingState?,
        syntheticBackdrop: Bool,
        errorMessage: String? = nil,
        deviceId: String? = nil
    ) {
        self.id = id
        self.title = title
        self.hostAddress = hostAddress
        self.hostOs = hostOs
        self.status = status
        self.canControl = canControl
        self.controlling = controlling
        self.audioMuted = audioMuted
        self.micEnabled = micEnabled
        self.remotePrivacyScreen = remotePrivacyScreen
        self.fullscreen = fullscreen
        self.controlBarHidden = controlBarHidden
        self.controlMenuOpen = controlMenuOpen
        self.activeInset = activeInset
        self.statsHudPinned = statsHudPinned
        self.staticFullColorEnabled = staticFullColorEnabled
        self.cursorMode = cursorMode
        self.resolution = resolution
        self.maxFps = maxFps
        self.bitrateMbps = bitrateMbps
        self.framePacing = framePacing
        self.hostDisplays = hostDisplays
        self.activeDisplayId = activeDisplayId
        self.telemetry = telemetry
        self.transferProgress = transferProgress
        self.largeClipboardPrompt = largeClipboardPrompt
        self.replayPreset = replayPreset
        self.rewind = rewind
        self.savedClipToast = savedClipToast
        self.coherence = coherence
        self.reconnecting = reconnecting
        self.syntheticBackdrop = syntheticBackdrop
        self.errorMessage = errorMessage
        self.deviceId = deviceId
    }
}

public enum ScreenEdge: String, CaseIterable, Identifiable, Codable, Sendable {
    case left
    case right
    case top
    case bottom

    public var id: String { rawValue }
}

public enum SidecarResolutionMode: String, CaseIterable, Identifiable, Codable, Sendable {
    case matchLocal
    case fhd1080p
    case qhd1440p
    case uhd4k

    public var id: String { rawValue }

    public func summary(_ s: L10nStrings) -> String {
        switch self {
        case .matchLocal: return "3024 × 1964 · 200% · 120 Hz"
        case .fhd1080p: return "1920 × 1080 · 100% · 120 Hz"
        case .qhd1440p: return "2560 × 1440 · 150% · 120 Hz"
        case .uhd4k: return "3840 × 2160 · 200% · 60 Hz"
        }
    }
}

public struct KvmPeerEdgeConfig: Codable, Equatable, Sendable {
    public var peerId: String
    public var peerLabel: String
    public var peerAddress: String
    public var edge: ScreenEdge
    public var enabled: Bool
}

public struct KvmSidecarState: Equatable, Sendable {
    public var sidecarTargetId: String?
    public var sidecarPlacement: ScreenEdge = .right
    public var sidecarResolution: SidecarResolutionMode = .matchLocal
    public var sidecarActive: Bool = false
    public var kvmEnabled: Bool = true
    public var edgeLockEnabled: Bool = false
    public var fullscreenGuard: Bool = true
    public var edges: [ScreenEdge: KvmPeerEdgeConfig] = [:]
}

public struct PendingApprovalRequest: Identifiable, Equatable, Sendable {
    public var id: String { requestId }
    public var requestId: String
    public var requester: String
    public var sourceIp: String
    public var requestedViewOnly: Bool
    public var remainingSecs: Int
    public var totalSecs: Int
}

public enum UpdatePhase: Equatable, Sendable {
    case idle
    case checking
    case upToDate
    case available(version: String, notes: String, assetName: String, sizeBytes: UInt64)
    case downloading(version: String, downloaded: UInt64, total: UInt64)
    case ready(version: String, sha256Verified: Bool)
}

public enum Formatters {
    public static func bytes(_ bytes: UInt64) -> String {
        let kb = 1024.0
        let mb = kb * 1024.0
        let gb = mb * 1024.0
        let v = Double(bytes)
        if v >= gb { return String(format: "%.2f GB", v / gb) }
        if v >= mb { return String(format: "%.1f MB", v / mb) }
        if v >= kb { return String(format: "%.0f KB", v / kb) }
        return "\(bytes) B"
    }

    public static func byteRate(_ bytesPerSec: Double) -> String {
        guard bytesPerSec.isFinite, bytesPerSec > 0 else { return "0 B/s" }
        return "\(bytes(UInt64(bytesPerSec)))/s"
    }

    public static func bitrate(_ bps: Double) -> String {
        guard bps.isFinite, bps > 0 else { return "—" }
        let mbps = bps / 1_000_000.0
        if mbps >= 1.0 { return String(format: "%.1f Mbps", mbps) }
        return String(format: "%.0f kbps", bps / 1000.0)
    }

    public static func latency(_ ms: Double) -> String {
        guard ms.isFinite, ms > 0 else { return "—" }
        if ms < 1.0 { return "<1 ms" }
        return String(format: "%.1f ms", ms)
    }
}
