import CoreGraphics
import CoreVideo
import CRemotersDesktop
import Foundation

public struct EngineEventPacket: Sendable {
    public let seq: UInt64
    public let kind: UInt32
    public let sessionId: UInt64
    public let payloadJSON: String?

    /// Decodes `herdr-core` Coding Agent Console events (`600..604`) into typed DTOs.
    public func decodeAgentEvent() -> EngineAgentEvent? {
        guard let payloadJSON, let data = payloadJSON.data(using: .utf8) else { return nil }
        let decoder = JSONDecoder()
        switch kind {
        case UInt32(REMOTERS_EVENT_AGENT_MACHINES_UPDATED):
            guard let machines = try? decoder.decode([AgentMachineDTO].self, from: data) else { return nil }
            return .machinesUpdated(machines)
        case UInt32(REMOTERS_EVENT_AGENT_TERMINALS_UPDATED):
            guard let machine = try? decoder.decode(AgentMachineDTO.self, from: data) else { return nil }
            return .terminalsUpdated(machine)
        case UInt32(REMOTERS_EVENT_AGENT_NOTIFICATION):
            guard let notification = try? decoder.decode(AgentNotificationDTO.self, from: data) else { return nil }
            return .notification(notification)
        case UInt32(REMOTERS_EVENT_AGENT_ATTACH_STATE):
            guard let attachState = try? decoder.decode(AgentAttachStateDTO.self, from: data) else { return nil }
            return .attachState(attachState)
        case UInt32(REMOTERS_EVENT_AGENT_FILE_PUT_RESULT):
            guard let filePut = try? decoder.decode(AgentFilePutResultDTO.self, from: data) else { return nil }
            return .filePutResult(filePut)
        default:
            return nil
        }
    }
}

public enum EngineAgentEvent: Equatable, Sendable {
    case machinesUpdated([AgentMachineDTO])
    case terminalsUpdated(AgentMachineDTO)
    case notification(AgentNotificationDTO)
    case attachState(AgentAttachStateDTO)
    case filePutResult(AgentFilePutResultDTO)
}

public struct EngineCallError: LocalizedError, Sendable {
    public let code: Int32
    public let message: String

    public var errorDescription: String? { message }
}

/// RAII wrapper around a `+1` retained `RemotersVideoFrame` returned by `crates/desktop-ffi`.
/// Guarantees `remoters_video_frame_release` is called exactly once on `deinit`.
public final class OwnedVideoFrame: @unchecked Sendable {
    private var raw: RemotersVideoFrame
    private var released = false

    public let sessionId: UInt64
    public let frameSeq: UInt64
    public let width: Int
    public let height: Int
    public let surfaceKind: UInt32
    public let frameSource: UInt32
    public let colorSpace: UInt32
    public let pixelFormatFourCC: OSType
    public let isHdr: Bool
    public let isSdr8Bit: Bool
    public let timestampUs: UInt64
    public let pixelBuffer: CVPixelBuffer?

    fileprivate init(raw: RemotersVideoFrame) {
        self.raw = raw
        self.sessionId = raw.session_id
        self.frameSeq = raw.frame_seq
        self.width = Int(raw.width)
        self.height = Int(raw.height)
        self.surfaceKind = raw.surface_kind
        self.frameSource = raw.frame_source
        self.colorSpace = raw.color_space
        self.pixelFormatFourCC = OSType(raw.pixel_format)
        self.isHdr = raw.is_hdr
        self.isSdr8Bit = raw.is_sdr_8bit
        self.timestampUs = raw.timestamp_us
        if raw.surface_kind == UInt32(REMOTERS_SURFACE_MACOS_CV_PIXEL_BUFFER),
           let ptr = raw.native_surface {
            // `native_surface` is +1 retained for the lifetime of `raw`; borrow into Swift ARC
            // (ARC retains it independently, and `remoters_video_frame_release` releases the C +1).
            self.pixelBuffer = Unmanaged<CVPixelBuffer>.fromOpaque(ptr).takeUnretainedValue()
        } else {
            self.pixelBuffer = nil
        }
    }

    deinit {
        if !released {
            released = true
            remoters_video_frame_release(&raw)
        }
    }
}

/// RAII wrapper around `RemotersStaticOverlayFrame` for lossless BGRA8 static text overlays.
public final class OwnedStaticOverlay: @unchecked Sendable {
    private var raw: RemotersStaticOverlayFrame
    private var released = false

    public let sessionId: UInt64
    public let generation: UInt64
    public let width: Int
    public let height: Int
    public let strideBytes: Int

    fileprivate init(raw: RemotersStaticOverlayFrame) {
        self.raw = raw
        self.sessionId = raw.session_id
        self.generation = raw.generation
        self.width = Int(raw.width)
        self.height = Int(raw.height)
        self.strideBytes = Int(raw.stride_bytes)
    }

    public func makeCGImage() -> CGImage? {
        guard width > 0, height > 0, let dataPtr = raw.bgra_data, raw.bgra_len >= strideBytes * height else {
            return nil
        }
        let copied = Data(bytes: dataPtr, count: strideBytes * height)
        guard let provider = CGDataProvider(data: copied as CFData) else { return nil }
        let bitmapInfo = CGBitmapInfo(
            rawValue: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        )
        return CGImage(
            width: width,
            height: height,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: strideBytes,
            space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: false,
            intent: .defaultIntent
        )
    }

    deinit {
        if !released {
            released = true
            remoters_static_overlay_release(&raw)
        }
    }
}

/// Thread-safe Swift bridge over `crates/desktop-ffi` (`REMOTERS_DESKTOP_ABI_VERSION == 1`).
///
/// Wakeup design (zero-drop 120Hz/144Hz invariant):
/// - `onWake` fires from background Rust/Tokio/decoder threads and MUST be fast & non-blocking.
/// - Video frame presentation is triggered on a dedicated `RunLoop.Mode.common` / GCD presenter
///   completely decoupled from SwiftUI `body` diffing so dragging/resizing `NSWindow`s never
///   stalls video frames.
public final class EngineBridge: @unchecked Sendable {
    private let handlersLock = NSLock()
    private var engineRWLock = pthread_rwlock_t()
    private var engine: OpaquePointer?
    private var isShutDown = false
    private var wakeHandlers: [UUID: @Sendable () -> Void] = [:]
    private var videoWakeHandlers: [UUID: @Sendable (UInt64, UInt32) -> Void] = [:]
    private var _onAgentOutput: (@Sendable (UInt64, Data) -> Void)?

    /// High-throughput raw PTY output callback wired directly to `remoters_engine_set_agent_output_callback`
    /// with zero JSON or base64 encoding. Automatically unregistered and silenced on `shutdown()`.
    public var onAgentOutput: (@Sendable (UInt64, Data) -> Void)? {
        get {
            handlersLock.lock()
            defer { handlersLock.unlock() }
            return _onAgentOutput
        }
        set {
            handlersLock.lock()
            _onAgentOutput = newValue
            handlersLock.unlock()

            let ctx = Unmanaged.passUnretained(self).toOpaque()
            if newValue != nil {
                _ = withEngine { ptr in
                    remoters_engine_set_agent_output_callback(
                        ptr,
                        { attachId, dataPtr, len, rawCtx in
                            guard let rawCtx, let dataPtr, len > 0 else { return }
                            let bridge = Unmanaged<EngineBridge>.fromOpaque(rawCtx).takeUnretainedValue()
                            let copied = Data(bytes: dataPtr, count: len)
                            bridge.fireAgentOutput(attachId: attachId, data: copied)
                        },
                        ctx
                    )
                }
            } else {
                _ = withEngine { ptr in
                    remoters_engine_set_agent_output_callback(ptr, nil, nil)
                }
            }
        }
    }

    public var abiVersion: UInt32 { remoters_abi_version() }
    public var engineVersion: String {
        guard let ptr = remoters_engine_version() else { return "unknown" }
        return String(cString: ptr)
    }

    public init(configDir: String? = nil, accountServerUrl: String? = nil, debugLogPath: String? = nil) {
        pthread_rwlock_init(&engineRWLock, nil)
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let configDirC = configDir.flatMap { strdup($0) }
        let serverUrlC = accountServerUrl.flatMap { strdup($0) }
        let debugLogC = debugLogPath.flatMap { strdup($0) }
        defer {
            free(configDirC)
            free(serverUrlC)
            free(debugLogC)
        }

        var cfg = RemotersEngineConfig(
            abi_version: REMOTERS_DESKTOP_ABI_VERSION,
            config_dir: configDirC,
            account_server_url: serverUrlC,
            debug_log_path: debugLogC,
            wake_callback: { rawCtx in
                guard let rawCtx else { return }
                let bridge = Unmanaged<EngineBridge>.fromOpaque(rawCtx).takeUnretainedValue()
                bridge.fireWake()
            },
            wake_user_data: ctx,
            video_wake_callback: { sessionId, frameSource, rawCtx in
                guard let rawCtx else { return }
                let bridge = Unmanaged<EngineBridge>.fromOpaque(rawCtx).takeUnretainedValue()
                bridge.fireVideoWake(sessionId: sessionId, frameSource: frameSource)
            },
            video_wake_user_data: ctx,
            d3d11_device: nil
        )
        var created: OpaquePointer?
        let status = remoters_engine_create(&cfg, &created)
        if status == REMOTERS_OK {
            self.engine = created
        }
    }

    deinit {
        shutdown()
        pthread_rwlock_destroy(&engineRWLock)
    }

    /// Thread-safe, UAF-free shutdown:
    /// 1. Silences native Rust callbacks (`remoters_engine_shutdown`) while holding `rdlock`
    ///    so no new callbacks fire and no deadlock occurs with concurrent readers.
    /// 2. Removes Swift wake handlers under `handlersLock`.
    /// 3. Acquires exclusive `wrlock` (draining every in-flight `withEngine` call on GCD/MainActor)
    ///    before clearing `engine` and invoking `remoters_engine_destroy`.
    public func shutdown() {
        pthread_rwlock_rdlock(&engineRWLock)
        let ptrForShutdown = isShutDown ? nil : engine
        if let ptr = ptrForShutdown {
            _ = remoters_engine_set_agent_output_callback(ptr, nil, nil)
            _ = remoters_engine_shutdown(ptr)
        }
        pthread_rwlock_unlock(&engineRWLock)

        handlersLock.lock()
        wakeHandlers.removeAll()
        videoWakeHandlers.removeAll()
        _onAgentOutput = nil
        handlersLock.unlock()

        pthread_rwlock_wrlock(&engineRWLock)
        let ptrToDestroy = engine
        engine = nil
        isShutDown = true
        pthread_rwlock_unlock(&engineRWLock)

        if let ptrToDestroy {
            remoters_engine_destroy(ptrToDestroy)
        }
    }

    @discardableResult
    public func addWakeHandler(_ handler: @escaping @Sendable () -> Void) -> UUID {
        let id = UUID()
        handlersLock.lock()
        wakeHandlers[id] = handler
        handlersLock.unlock()
        return id
    }

    public func removeWakeHandler(_ id: UUID) {
        handlersLock.lock()
        wakeHandlers.removeValue(forKey: id)
        handlersLock.unlock()
    }

    /// Registers a direct zero-overhead video frame ready handler invoked via
    /// `RemotersEngineConfig.video_wake_callback` (completely bypassing `EventQueue` mutex
    /// and UI main-thread polling for zero-drop 120Hz/144Hz/360Hz presentation).
    @discardableResult
    public func addVideoWakeHandler(_ handler: @escaping @Sendable (UInt64, UInt32) -> Void) -> UUID {
        let id = UUID()
        handlersLock.lock()
        videoWakeHandlers[id] = handler
        handlersLock.unlock()
        return id
    }

    public func removeVideoWakeHandler(_ id: UUID) {
        handlersLock.lock()
        videoWakeHandlers.removeValue(forKey: id)
        handlersLock.unlock()
    }

    private func fireWake() {
        handlersLock.lock()
        let handlers = Array(wakeHandlers.values)
        handlersLock.unlock()
        for handler in handlers {
            handler()
        }
    }

    private func fireVideoWake(sessionId: UInt64, frameSource: UInt32) {
        handlersLock.lock()
        let handlers = Array(videoWakeHandlers.values)
        handlersLock.unlock()
        for handler in handlers {
            handler(sessionId, frameSource)
        }
    }

    private func fireAgentOutput(attachId: UInt64, data: Data) {
        handlersLock.lock()
        let handler = _onAgentOutput
        handlersLock.unlock()
        handler?(attachId, data)
    }

    /// Holds shared `pthread_rwlock_rdlock` across the entire `body(ptr)` execution so
    /// `shutdown()` cannot destroy `RemotersEngine*` while an off-main-thread call is in flight.
    private func withEngine<T>(_ body: (OpaquePointer) -> T) -> T? {
        pthread_rwlock_rdlock(&engineRWLock)
        defer { pthread_rwlock_unlock(&engineRWLock) }
        guard !isShutDown, let ptr = engine else { return nil }
        return body(ptr)
    }

    // MARK: - Event Queue

    public func drainEvents(maxCount: Int = 256) -> [EngineEventPacket] {
        withEngine { ptr in
            var result: [EngineEventPacket] = []
            for _ in 0..<maxCount {
                var ev = RemotersEvent()
                var hasEvent = false
                let status = remoters_engine_poll_event(ptr, &ev, &hasEvent)
                if status != REMOTERS_OK || !hasEvent {
                    break
                }
                let payload = ev.payload_json.map { String(cString: $0) }
                result.append(EngineEventPacket(
                    seq: ev.seq,
                    kind: ev.kind,
                    sessionId: ev.session_id,
                    payloadJSON: payload
                ))
                remoters_event_free(&ev)
            }
            return result
        } ?? []
    }

    // MARK: - Zero-Copy Video & Static-RGB Overlay

    public func acquireVideoFrame(sessionId: UInt64, lastSeenSeq: UInt64) -> OwnedVideoFrame? {
        withEngine { ptr in
            var frame = RemotersVideoFrame()
            var hasNew = false
            let status = remoters_session_acquire_video_frame(ptr, sessionId, lastSeenSeq, &frame, &hasNew)
            guard status == REMOTERS_OK, hasNew else { return nil }
            return OwnedVideoFrame(raw: frame)
        } ?? nil
    }

    public func acquireRewindFrame(sessionId: UInt64, lastSeenSeq: UInt64) -> OwnedVideoFrame? {
        withEngine { ptr in
            var frame = RemotersVideoFrame()
            var hasNew = false
            let status = remoters_session_acquire_rewind_frame(ptr, sessionId, lastSeenSeq, &frame, &hasNew)
            guard status == REMOTERS_OK, hasNew else { return nil }
            return OwnedVideoFrame(raw: frame)
        } ?? nil
    }

    public func acquireStaticOverlay(
        sessionId: UInt64,
        lastSeenGeneration: UInt64
    ) -> (active: Bool, overlay: OwnedStaticOverlay?) {
        withEngine { ptr in
            var raw = RemotersStaticOverlayFrame()
            var active = false
            var changed = false
            let status = remoters_session_acquire_static_overlay(
                ptr, sessionId, lastSeenGeneration, &raw, &active, &changed
            )
            guard status == REMOTERS_OK else { return (false, nil) }
            if active && changed {
                return (true, OwnedStaticOverlay(raw: raw))
            }
            return (active, nil)
        } ?? (false, nil)
    }

    // MARK: - Input Fast-Path

    public func sendPointerMove(sessionId: UInt64, x: UInt16, y: UInt16) {
        _ = withEngine { remoters_session_send_pointer_move($0, sessionId, x, y) }
    }

    public func sendPointerButton(sessionId: UInt64, x: UInt16, y: UInt16, button: UInt8, down: Bool) {
        _ = withEngine { remoters_session_send_pointer_button($0, sessionId, x, y, button, down) }
    }

    public func sendKey(sessionId: UInt64, vkCode: UInt16, down: Bool) {
        _ = withEngine { remoters_session_send_key($0, sessionId, vkCode, down) }
    }

    public func sendTextInput(sessionId: UInt64, text: String) {
        _ = withEngine { ptr in
            text.withCString { remoters_session_send_text_input(ptr, sessionId, $0) }
        }
    }

    public func sendScroll(sessionId: UInt64, x: UInt16, y: UInt16, vertical: Int16, horizontal: Int16) {
        _ = withEngine { remoters_session_send_scroll($0, sessionId, x, y, vertical, horizontal) }
    }

    public func sendReleaseAll(sessionId: UInt64) {
        _ = withEngine { remoters_session_send_release_all($0, sessionId) }
    }

    public func sendFiles(
        sessionId: UInt64,
        paths: [String],
        coherenceWindowId: UInt64 = 0,
        dropPoint: CGPoint? = nil,
        isClipboard: Bool = false
    ) {
        guard let data = try? JSONSerialization.data(withJSONObject: paths),
              let json = String(data: data, encoding: .utf8) else { return }
        _ = withEngine { ptr in
            var transferId: UInt64 = 0
            return json.withCString {
                remoters_session_send_files(
                    ptr,
                    sessionId,
                    $0,
                    coherenceWindowId,
                    dropPoint != nil,
                    Float(dropPoint?.x ?? 0),
                    Float(dropPoint?.y ?? 0),
                    isClipboard,
                    &transferId
                )
            }
        }
    }

    // MARK: - Settings, Account, Host, Session & Coherence Controls

    private static func takeOwnedString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr else { return nil }
        defer { remoters_string_free(ptr) }
        return String(cString: ptr)
    }

    private static func lastError(fallbackStatus: Int32) -> EngineCallError {
        let msg = takeOwnedString(remoters_last_error_message())
            ?? "Engine call failed (status \(fallbackStatus))."
        return EngineCallError(code: fallbackStatus, message: msg)
    }

    private func fetchJSON(_ call: (OpaquePointer, UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> RemotersStatus) -> String? {
        withEngine { ptr in
            var raw: UnsafeMutablePointer<CChar>?
            let status = call(ptr, &raw)
            guard status == REMOTERS_OK else {
                remoters_string_free(raw)
                return nil
            }
            return Self.takeOwnedString(raw)
        } ?? nil
    }

    public func getSettingsJSON() -> String? {
        fetchJSON { remoters_settings_get_json($0, $1) }
    }

    public func getLocalAddressesJSON() -> String? {
        var raw: UnsafeMutablePointer<CChar>?
        let status = remoters_network_local_addresses_json(&raw)
        guard status == REMOTERS_OK else {
            remoters_string_free(raw)
            return nil
        }
        return Self.takeOwnedString(raw)
    }

    public func getLocalDisplaysJSON() -> String? {
        var raw: UnsafeMutablePointer<CChar>?
        let status = remoters_display_list_local_json(&raw)
        guard status == REMOTERS_OK else {
            remoters_string_free(raw)
            return nil
        }
        return Self.takeOwnedString(raw)
    }

    public func refreshDiscovery() {
        _ = withEngine { remoters_discovery_refresh($0) }
    }

    public func getDiscoveryHostsJSON() -> String? {
        fetchJSON { remoters_discovery_get_hosts_json($0, $1) }
    }

    public func getAccountStateJSON() -> String? {
        fetchJSON { remoters_account_get_state_json($0, $1) }
    }

    public func signIn(
        serverUrl: String,
        username: String,
        password: String,
        totpCode: String?
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            serverUrl.withCString { urlC in
                username.withCString { userC in
                    password.withCString { passC in
                        let status: RemotersStatus = if let totp = totpCode, !totp.isEmpty {
                            totp.withCString { remoters_account_sign_in(ptr, urlC, userC, passC, $0) }
                        } else {
                            remoters_account_sign_in(ptr, urlC, userC, passC, nil)
                        }
                        if status == REMOTERS_OK {
                            return .success(())
                        }
                        return .failure(Self.lastError(fallbackStatus: status))
                    }
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func register(
        serverUrl: String,
        username: String,
        password: String,
        displayName: String?,
        inviteCode: String?
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            serverUrl.withCString { urlC in
                username.withCString { userC in
                    password.withCString { passC in
                        let dispC = displayName.flatMap { $0.isEmpty ? nil : strdup($0) }
                        let invC = inviteCode.flatMap { $0.isEmpty ? nil : strdup($0) }
                        defer {
                            free(dispC)
                            free(invC)
                        }
                        let status = remoters_account_register(ptr, urlC, userC, passC, dispC, invC)
                        if status == REMOTERS_OK {
                            return .success(())
                        }
                        return .failure(Self.lastError(fallbackStatus: status))
                    }
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func signOut() {
        _ = withEngine { remoters_account_sign_out($0) }
    }

    public func refreshDevices() {
        _ = withEngine { remoters_account_refresh_devices($0) }
    }

    public func deleteDevice(deviceId: String) {
        _ = withEngine { ptr in
            deviceId.withCString { remoters_account_delete_device(ptr, $0) }
        }
    }

    @discardableResult
    public func wakeDevice(deviceId: String) -> UInt64? {
        withEngine { ptr in
            var reqId: UInt64 = 0
            let status = deviceId.withCString { remoters_account_wake_device(ptr, $0, &reqId) }
            return status == REMOTERS_OK ? reqId : nil
        } ?? nil
    }

    public func getHostStateJSON() -> String? {
        fetchJSON { remoters_host_get_state_json($0, $1) }
    }

    public func startHost(config: [String: Any]) -> Result<Void, EngineCallError> {
        guard let data = try? JSONSerialization.data(withJSONObject: config),
              let json = String(data: data, encoding: .utf8) else {
            return .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_ARG), message: "Invalid host config."))
        }
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status = json.withCString { remoters_host_start(ptr, $0) }
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func stopHost() {
        _ = withEngine { remoters_host_stop($0) }
    }

    public func rotatePairingCode() {
        _ = withEngine { remoters_host_rotate_pairing_code($0) }
    }

    public func setHostControlMode(_ mode: HostControlMode) {
        let raw = mode == .singleController
            ? UInt32(REMOTERS_CONTROL_MODE_SINGLE_CONTROLLER)
            : UInt32(REMOTERS_CONTROL_MODE_COLLABORATIVE)
        _ = withEngine { remoters_host_set_control_mode($0, raw) }
    }

    public func setHostPrivacyScreen(_ enabled: Bool) {
        _ = withEngine { remoters_host_set_privacy_screen($0, enabled) }
    }

    public func pollServiceStatus() {
        _ = withEngine { remoters_service_poll_status($0) }
    }

    public func setLocale(_ locale: AppLocale) {
        _ = withEngine { ptr in
            locale.rawValue.withCString { remoters_i18n_set_locale(ptr, $0) }
        }
    }

    public func setTheme(_ pref: ThemePreference) {
        let raw: RemotersThemePreference = switch pref {
        case .system: UInt32(REMOTERS_THEME_SYSTEM)
        case .light: UInt32(REMOTERS_THEME_LIGHT)
        case .dark: UInt32(REMOTERS_THEME_DARK)
        }
        _ = withEngine { remoters_theme_set($0, raw) }
    }

    public func openSessionWithError(params: [String: Any]) -> Result<UInt64, EngineCallError> {
        guard let data = try? JSONSerialization.data(withJSONObject: params),
              let json = String(data: data, encoding: .utf8) else {
            return .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_ARG), message: "Invalid connection parameters."))
        }
        let result: Result<UInt64, EngineCallError>? = withEngine { ptr in
            var sid: UInt64 = 0
            let status = json.withCString { remoters_session_open(ptr, $0, &sid) }
            if status == REMOTERS_OK {
                return .success(sid)
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func openSession(params: [String: Any]) -> UInt64? {
        try? openSessionWithError(params: params).get()
    }

    public func getSessionTelemetryJSON(sessionId: UInt64) -> String? {
        fetchJSON { remoters_session_get_telemetry_json($0, sessionId, $1) }
    }

    public func closeSession(_ sessionId: UInt64) {
        _ = withEngine { remoters_session_close($0, sessionId) }
    }

    public func reconnectSession(_ sessionId: UInt64) {
        _ = withEngine { remoters_session_reconnect($0, sessionId) }
    }

    public func setAudioMuted(sessionId: UInt64, muted: Bool) {
        _ = withEngine { remoters_session_set_audio_muted($0, sessionId, muted) }
    }

    public func setMicEnabled(sessionId: UInt64, enabled: Bool) {
        _ = withEngine { remoters_session_set_mic_enabled($0, sessionId, enabled) }
    }

    public func setRemotePrivacy(sessionId: UInt64, enabled: Bool) {
        _ = withEngine { remoters_session_set_remote_privacy($0, sessionId, enabled) }
    }

    public func setStaticRgbEnabled(sessionId: UInt64, enabled: Bool) {
        _ = withEngine { remoters_session_set_static_rgb_enabled($0, sessionId, enabled) }
    }

    public func setBitrate(sessionId: UInt64, mbps: UInt16) {
        _ = withEngine { remoters_session_set_bitrate($0, sessionId, mbps) }
    }

    public func setFramePacing(sessionId: UInt64, mode: FramePacingMode) {
        let raw: RemotersFramePacing = mode == .balanced
            ? UInt8(REMOTERS_PACING_BALANCED)
            : UInt8(REMOTERS_PACING_LOWEST_LATENCY)
        _ = withEngine { remoters_session_set_frame_pacing($0, sessionId, raw) }
    }

    public func switchDisplay(sessionId: UInt64, displayId: String) {
        _ = withEngine { ptr in
            displayId.withCString { remoters_session_switch_display(ptr, sessionId, $0) }
        }
    }

    public func setReplayPreset(sessionId: UInt64, seconds: UInt32) {
        _ = withEngine { remoters_session_set_replay_preset($0, sessionId, seconds) }
    }

    public func saveReplayClip(sessionId: UInt64) {
        _ = withEngine { remoters_session_save_replay_clip($0, sessionId, nil) }
    }

    @discardableResult
    public func enterRewind(sessionId: UInt64) -> Bool {
        withEngine { remoters_session_rewind_enter($0, sessionId) == REMOTERS_OK } ?? false
    }

    public func getReplayStatus(sessionId: UInt64) -> [String: Any]? {
        guard let json = fetchJSON({ remoters_session_get_replay_status_json($0, sessionId, $1) }),
              let data = json.data(using: .utf8) else {
            return nil
        }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    public func exitRewind(sessionId: UInt64) {
        _ = withEngine { remoters_session_rewind_exit($0, sessionId) }
    }

    public func rewindSeek(sessionId: UInt64, positionUs: UInt64) {
        _ = withEngine { remoters_session_rewind_seek($0, sessionId, positionUs) }
    }

    public func rewindSetPlaying(sessionId: UInt64, playing: Bool) {
        _ = withEngine { remoters_session_rewind_set_playing($0, sessionId, playing) }
    }

    public func setCoherenceEnabled(sessionId: UInt64, enabled: Bool) {
        _ = withEngine { remoters_session_coherence_set_enabled($0, sessionId, enabled) }
    }

    public func listCoherenceApps(sessionId: UInt64) {
        _ = withEngine { remoters_session_coherence_list_apps($0, sessionId) }
    }

    public func sendCoherenceCommand(sessionId: UInt64, command: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: command),
              let json = String(data: data, encoding: .utf8) else { return }
        _ = withEngine { ptr in
            json.withCString { remoters_session_coherence_send_command_json(ptr, sessionId, $0) }
        }
    }

    public func respondApproval(requestId: String, approved: Bool, viewOnly: Bool) {
        _ = withEngine { ptr in
            requestId.withCString { remoters_host_respond_approval(ptr, $0, approved, viewOnly) }
        }
    }

    public func setKvmEnabled(_ enabled: Bool) {
        _ = withEngine { remoters_kvm_set_enabled($0, enabled) }
    }

    // MARK: - Multi-Machine Coding Agent Console (`herdr-core`)

    public func agentListMachinesJSON() -> String? {
        fetchJSON { remoters_agent_list_machines_json($0, $1) }
    }

    @discardableResult
    public func agentConnectMachine(
        machineId: String,
        displayName: String,
        address: String,
        pairingCode: String,
        relayFallbackJSON: String? = nil
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                displayName.withCString { nameC in
                    address.withCString { addrC in
                        pairingCode.withCString { codeC in
                            let relayC = relayFallbackJSON.flatMap { $0.isEmpty ? nil : strdup($0) }
                            defer { free(relayC) }
                            let status = remoters_agent_connect_machine(
                                ptr,
                                idC,
                                nameC,
                                addrC,
                                codeC,
                                relayC
                            )
                            if status == REMOTERS_OK {
                                return .success(())
                            }
                            return .failure(Self.lastError(fallbackStatus: status))
                        }
                    }
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentDisconnectMachine(machineId: String) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status = machineId.withCString { remoters_agent_disconnect_machine(ptr, $0) }
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func agentRunTerminal(
        machineId: String,
        paramsJSON: String
    ) -> Result<String, EngineCallError> {
        let result: Result<String, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                paramsJSON.withCString { paramsC in
                    var raw: UnsafeMutablePointer<CChar>?
                    let status = remoters_agent_run_terminal(ptr, idC, paramsC, &raw)
                    if status == REMOTERS_OK, let json = Self.takeOwnedString(raw) {
                        return .success(json)
                    }
                    remoters_string_free(raw)
                    return .failure(Self.lastError(fallbackStatus: status))
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func agentAttachTerminal(
        machineId: String,
        terminalAddress: String,
        cols: UInt16,
        rows: UInt16
    ) -> Result<UInt64, EngineCallError> {
        let result: Result<UInt64, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                terminalAddress.withCString { addrC in
                    var attachId: UInt64 = 0
                    let status = remoters_agent_attach_terminal(ptr, idC, addrC, cols, rows, &attachId)
                    if status == REMOTERS_OK {
                        return .success(attachId)
                    }
                    return .failure(Self.lastError(fallbackStatus: status))
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentDetachTerminal(attachId: UInt64) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status = remoters_agent_detach_terminal(ptr, attachId)
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentSendBytes(
        attachId: UInt64,
        data: Data,
        automaticInput: Bool = false
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status: RemotersStatus = data.withUnsafeBytes { rawBuf in
                let ptrBytes = rawBuf.bindMemory(to: UInt8.self).baseAddress
                return remoters_agent_send_bytes(ptr, attachId, ptrBytes, rawBuf.count, automaticInput)
            }
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentResizeTerminal(
        attachId: UInt64,
        cols: UInt16,
        rows: UInt16
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status = remoters_agent_resize_terminal(ptr, attachId, cols, rows)
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentSetFocus(attachId: UInt64, focused: Bool) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            let status = remoters_agent_set_focus(ptr, attachId, focused)
            if status == REMOTERS_OK {
                return .success(())
            }
            return .failure(Self.lastError(fallbackStatus: status))
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentInterruptTerminal(
        machineId: String,
        terminalAddress: String
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                terminalAddress.withCString { addrC in
                    let status = remoters_agent_interrupt_terminal(ptr, idC, addrC)
                    if status == REMOTERS_OK {
                        return .success(())
                    }
                    return .failure(Self.lastError(fallbackStatus: status))
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentKillTerminal(
        machineId: String,
        terminalAddress: String
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                terminalAddress.withCString { addrC in
                    let status = remoters_agent_kill_terminal(ptr, idC, addrC)
                    if status == REMOTERS_OK {
                        return .success(())
                    }
                    return .failure(Self.lastError(fallbackStatus: status))
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    @discardableResult
    public func agentRemoveTerminal(
        machineId: String,
        terminalAddress: String
    ) -> Result<Void, EngineCallError> {
        let result: Result<Void, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                terminalAddress.withCString { addrC in
                    let status = remoters_agent_remove_terminal(ptr, idC, addrC)
                    if status == REMOTERS_OK {
                        return .success(())
                    }
                    return .failure(Self.lastError(fallbackStatus: status))
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    public func agentPutFile(
        machineId: String,
        terminalAddress: String,
        localFilePath: String
    ) -> Result<UInt64, EngineCallError> {
        let result: Result<UInt64, EngineCallError>? = withEngine { ptr in
            machineId.withCString { idC in
                terminalAddress.withCString { addrC in
                    localFilePath.withCString { pathC in
                        var reqId: UInt64 = 0
                        let status = remoters_agent_put_file(ptr, idC, addrC, pathC, &reqId)
                        if status == REMOTERS_OK {
                            return .success(reqId)
                        }
                        return .failure(Self.lastError(fallbackStatus: status))
                    }
                }
            }
        }
        return result ?? .failure(EngineCallError(code: Int32(REMOTERS_ERR_INVALID_STATE), message: "Engine is not initialized."))
    }

    // MARK: - Early CLI Mode Passthrough (Daemon / Agent / Virtual Display Worker)

    public static func tryRunCliMode(arguments: [String]) -> Int32? {
        let cStrings = arguments.map { strdup($0) }
        defer { cStrings.forEach { free($0) } }
        var constPtrs: [UnsafePointer<CChar>?] = cStrings.map { UnsafePointer($0) }
        var handled = false
        var exitCode: Int32 = 0
        let status = constPtrs.withUnsafeMutableBufferPointer { buf in
            remoters_run_cli_mode(Int32(arguments.count), buf.baseAddress, &handled, &exitCode)
        }
        guard status == REMOTERS_OK, handled else { return nil }
        return exitCode
    }
}
