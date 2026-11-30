import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import CRemotersDesktop
import QuartzCore

/// Pure crop placement, HiDPI projection scale, and input coordinate math for projecting
/// remote Coherence windows from a shared `screenWidth x screenHeight` remote frame into local
/// macOS `NSWindow` surfaces.
public struct CoherenceCropPlacement: Equatable, Sendable {
    public let offsetX: CGFloat
    public let offsetY: CGFloat
    public let drawWidth: CGFloat
    public let drawHeight: CGFloat

    public static func compute(
        windowRect: CoherenceWindowRect,
        screenWidth: Int,
        screenHeight: Int,
        canvasWidth: CGFloat,
        canvasHeight: CGFloat
    ) -> CoherenceCropPlacement? {
        guard screenWidth > 0, screenHeight > 0,
              windowRect.width > 0, windowRect.height > 0,
              canvasWidth > 0, canvasHeight > 0 else {
            return nil
        }
        let scaleX = canvasWidth / CGFloat(windowRect.width)
        let scaleY = canvasHeight / CGFloat(windowRect.height)
        let drawW = CGFloat(screenWidth) * scaleX
        let drawH = CGFloat(screenHeight) * scaleY
        let offsetX = -CGFloat(windowRect.x) * scaleX
        // AppKit CALayer origin is bottom-left; convert top-left host Y into bottom-left offset.
        let hostBottom = CGFloat(windowRect.y + windowRect.height)
        let offsetY = -(CGFloat(screenHeight) - hostBottom) * scaleY
        return CoherenceCropPlacement(
            offsetX: offsetX,
            offsetY: offsetY,
            drawWidth: drawW,
            drawHeight: drawH
        )
    }

    /// Maps an AppKit view-local point (`bounds` bottom-left origin) into full-desktop normalized
    /// host coordinates `0...65535` (top-left origin).
    public static func mapLocalPointToHostNormalized(
        localPoint: CGPoint,
        canvasSize: CGSize,
        windowRect: CoherenceWindowRect,
        screenWidth: Int,
        screenHeight: Int,
        clamp: Bool
    ) -> (UInt16, UInt16)? {
        guard screenWidth > 0, screenHeight > 0,
              windowRect.width > 0, windowRect.height > 0,
              canvasSize.width > 0, canvasSize.height > 0 else {
            return nil
        }
        let rx = localPoint.x / canvasSize.width
        // Flip AppKit bottom-left Y to top-left host Y.
        let ry = 1.0 - (localPoint.y / canvasSize.height)
        if !clamp && (rx < 0.0 || rx > 1.0 || ry < 0.0 || ry > 1.0) {
            return nil
        }
        let hostX = CGFloat(windowRect.x) + min(1.0, max(0.0, rx)) * CGFloat(windowRect.width)
        let hostY = CGFloat(windowRect.y) + min(1.0, max(0.0, ry)) * CGFloat(windowRect.height)
        let nx = hostX / CGFloat(screenWidth)
        let ny = hostY / CGFloat(screenHeight)
        if !clamp && (nx < 0.0 || nx > 1.0 || ny < 0.0 || ny > 1.0) {
            return nil
        }
        let ux = UInt16((min(1.0, max(0.0, nx)) * 65535.0).rounded())
        let uy = UInt16((min(1.0, max(0.0, ny)) * 65535.0).rounded())
        return (ux, uy)
    }

    /// Computes a crisp HiDPI projection scale mapping host physical pixels into local macOS
    /// points while keeping a full remote screen comfortably inside `0.85` of `visibleFrame`.
    public static func computeProjectionScale(
        screenWidth: Int,
        screenHeight: Int,
        visibleFrame: CGRect,
        backingScale: CGFloat
    ) -> CGFloat {
        let naturalScale = 1.0 / max(1.0, backingScale)
        guard screenWidth > 0, screenHeight > 0,
              visibleFrame.width > 0, visibleFrame.height > 0 else {
            return min(1.0, max(0.25, naturalScale))
        }
        let fitX = (visibleFrame.width * 0.85) / CGFloat(screenWidth)
        let fitY = (visibleFrame.height * 0.85) / CGFloat(screenHeight)
        return min(1.0, max(0.25, min(naturalScale, min(fitX, fitY))))
    }

    /// Defensive client-side filter matching host pruning: excludes minimized, empty,
    /// full-screen/near-full-screen (`>= 85%`) overlay popups, and orphan unowned popups
    /// (except compact system context menus).
    public static func shouldProjectWindow(
        _ descriptor: CoherenceWindowDescriptor,
        screenWidth: Int,
        screenHeight: Int,
        visibleTopLevelIds: Set<UInt64>,
        visibleTopLevelPids: Set<UInt32>
    ) -> Bool {
        guard descriptor.state != .minimized,
              descriptor.bounds.width > 0,
              descriptor.bounds.height > 0 else {
            return false
        }
        guard descriptor.isPopup else {
            return true
        }
        if screenWidth > 0, screenHeight > 0,
           descriptor.bounds.width * 100 >= screenWidth * 85,
           descriptor.bounds.height * 100 >= screenHeight * 85 {
            return false
        }
        let hasVisibleOwner =
            (descriptor.ownerId.map { visibleTopLevelIds.contains($0) } ?? false)
            || (descriptor.pid != 0 && visibleTopLevelPids.contains(descriptor.pid))
        let isCompactMenu =
            descriptor.title == "Menu"
            && (screenWidth == 0 || descriptor.bounds.width <= screenWidth / 2)
            && (screenHeight == 0 || descriptor.bounds.height <= (screenHeight * 80) / 100)
        return hasVisibleOwner || isCompactMenu
    }
}

/// Borderless native `NSWindow` capable of becoming key/main for projected remote windows.
public final class CoherenceProjectedWindow: NSWindow {
    public let isPopupWindow: Bool

    public init(
        contentRect: NSRect,
        styleMask: NSWindow.StyleMask,
        isPopupWindow: Bool
    ) {
        self.isPopupWindow = isPopupWindow
        super.init(contentRect: contentRect, styleMask: styleMask, backing: .buffered, defer: false)
    }

    public override var canBecomeKey: Bool { true }
    public override var canBecomeMain: Bool { !isPopupWindow }
}

/// Thread-safe helper encapsulating `AVSampleBufferVideoRenderer` + format description cache
/// so crop layers can enqueue zero-copy `CVPixelBuffer`s directly from `OffMainVideoPresenter`'s
/// `.userInteractive` serial GCD queue with zero MainActor hops.
private final class CropVideoRendererBox: @unchecked Sendable {
    private let renderer: AVSampleBufferVideoRenderer
    private let lock = NSLock()
    private var sampleSeq: Int64 = 1
    private var cachedKey: FormatDescCacheKey?
    private var cachedFormatDesc: CMVideoFormatDescription?

    init(renderer: AVSampleBufferVideoRenderer) {
        self.renderer = renderer
    }

    func present(pixelBuffer: CVPixelBuffer, isHdr: Bool) {
        if renderer.status == .failed || renderer.requiresFlushToResumeDecoding || !renderer.isReadyForMoreMediaData {
            renderer.flush()
        }
        VideoColorAndGeometry.normalizeColorAttachments(on: pixelBuffer, isHdr: isHdr)
        lock.lock()
        let sample = VideoColorAndGeometry.makeImmediateSampleBuffer(
            pixelBuffer: pixelBuffer,
            sampleSeq: sampleSeq,
            isHdr: isHdr,
            cachedKey: &cachedKey,
            cachedFormatDesc: &cachedFormatDesc
        )
        sampleSeq = sampleSeq == Int64.max ? 1 : sampleSeq + 1
        lock.unlock()
        if let sample {
            renderer.enqueue(sample)
        }
    }
}

/// Interactive hardware-cropped `AVSampleBufferDisplayLayer` host for a single projected Coherence window.
/// Shares the exact same `CVPixelBuffer` as the primary session without duplicate decoding,
/// and forwards pointer, scroll, keyboard, IME text, and file drops directly to the remote window.
private final class CoherenceCropSurfaceView: NSView, @preconcurrency NSTextInputClient {
    private let clipLayer = CALayer()
    private let displayLayer = AVSampleBufferDisplayLayer()
    private let keyForwarder = RemoteKeyboardForwarder()
    private var trackingAreaRef: NSTrackingArea?
    let rendererBox: CropVideoRendererBox

    var descriptor: CoherenceWindowDescriptor
    var screenWidth: Int
    var screenHeight: Int

    weak var bridge: EngineBridge?
    var sessionId: UInt64 = 0
    var hostOs: HostOS = .macos
    var canControl: Bool = true
    var swapCmdCtrl: Bool = false
    var onRequestRemoteFocus: (() -> Void)?
    var onExitCoherence: (() -> Void)?

    init(descriptor: CoherenceWindowDescriptor, screenWidth: Int, screenHeight: Int) {
        self.descriptor = descriptor
        self.screenWidth = screenWidth
        self.screenHeight = screenHeight
        self.rendererBox = CropVideoRendererBox(renderer: displayLayer.sampleBufferRenderer)
        super.init(frame: .zero)
        registerForDraggedTypes([.fileURL])
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        clipLayer.masksToBounds = true
        clipLayer.isOpaque = true
        clipLayer.backgroundColor = CGColor(red: 0.06, green: 0.07, blue: 0.09, alpha: 1)
        displayLayer.videoGravity = .resize
        displayLayer.masksToBounds = false
        clipLayer.addSublayer(displayLayer)
        self.layer = clipLayer
        self.wantsLayer = true
        CATransaction.commit()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    override var acceptsFirstResponder: Bool { true }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok && canControl {
            NSEvent.isMouseCoalescingEnabled = false
        }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        NSEvent.isMouseCoalescingEnabled = true
        keyForwarder.resetState(bridge: bridge, sessionId: sessionId)
        return super.resignFirstResponder()
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        updateCropFrame()
    }

    override func layout() {
        super.layout()
        updateCropFrame()
    }

    func updateCropFrame() {
        let scale = window?.backingScaleFactor ?? 2.0
        guard let crop = CoherenceCropPlacement.compute(
            windowRect: descriptor.bounds,
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            canvasWidth: bounds.width,
            canvasHeight: bounds.height
        ) else { return }

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        clipLayer.contentsScale = scale
        displayLayer.frame = CGRect(
            x: crop.offsetX,
            y: crop.offsetY,
            width: crop.drawWidth,
            height: crop.drawHeight
        )
        displayLayer.contentsScale = scale
        CATransaction.commit()
    }

    private func normalizedPoint(for event: NSEvent, clamp: Bool) -> (UInt16, UInt16)? {
        let local = convert(event.locationInWindow, from: nil)
        return CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: local,
            canvasSize: bounds.size,
            windowRect: descriptor.bounds,
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            clamp: clamp
        )
    }

    private func handleLocalHotkey(_ hotkey: LocalSessionHotkey) {
        if hotkey == .toggleCoherence {
            onExitCoherence?()
        }
    }

    override func mouseMoved(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    override func mouseDragged(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    override func rightMouseDragged(with event: NSEvent) { mouseDragged(with: event) }
    override func otherMouseDragged(with event: NSEvent) { mouseDragged(with: event) }

    private func activateSurfaceForInput() {
        window?.makeKeyAndOrderFront(nil)
        window?.makeFirstResponder(self)
        onRequestRemoteFocus?()
    }

    override func mouseDown(with event: NSEvent) {
        activateSurfaceForInput()
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        NSEvent.isMouseCoalescingEnabled = false
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_LEFT), down: true)
    }

    override func mouseUp(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_LEFT), down: false)
    }

    override func rightMouseDown(with event: NSEvent) {
        activateSurfaceForInput()
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_RIGHT), down: true)
    }

    override func rightMouseUp(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_RIGHT), down: false)
    }

    override func otherMouseDown(with event: NSEvent) {
        activateSurfaceForInput()
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_MIDDLE), down: true)
    }

    override func otherMouseUp(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerButton(sessionId: sessionId, x: x, y: y, button: UInt8(REMOTERS_MOUSE_MIDDLE), down: false)
    }

    override func scrollWheel(with event: NSEvent) {
        guard canControl else { return }
        onRequestRemoteFocus?()
        guard let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        let scale: CGFloat = event.hasPreciseScrollingDeltas ? 4.0 : 120.0
        let v = Int16(max(-32000, min(32000, Int((event.scrollingDeltaY * scale).rounded()))))
        let h = Int16(max(-32000, min(32000, Int((-event.scrollingDeltaX * scale).rounded()))))
        bridge?.sendScroll(sessionId: sessionId, x: x, y: y, vertical: v, horizontal: h)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self else {
            return super.performKeyEquivalent(with: event)
        }
        return keyForwarder.handlePerformKeyEquivalent(
            with: event,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl,
            onLocalHotkey: { [weak self] hk in self?.handleLocalHotkey(hk) }
        )
    }

    override func keyDown(with event: NSEvent) {
        keyForwarder.handleKeyDown(
            with: event,
            inputContext: inputContext,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl,
            onLocalHotkey: { [weak self] hk in self?.handleLocalHotkey(hk) }
        )
    }

    override func keyUp(with event: NSEvent) {
        keyForwarder.handleKeyUp(
            with: event,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl,
            canSend: canControl
        )
    }

    override func flagsChanged(with event: NSEvent) {
        guard canControl else { return }
        keyForwarder.syncModifiers(
            event.modifierFlags,
            bridge: bridge,
            sessionId: sessionId,
            hostOs: hostOs,
            swapCmdCtrl: swapCmdCtrl
        )
    }

    // MARK: - NSTextInputClient

    func insertText(_ string: Any, replacementRange: NSRange) {
        keyForwarder.handleInsertText(string, bridge: bridge, sessionId: sessionId, canSend: canControl)
    }

    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        keyForwarder.handleSetMarkedText(string)
    }

    func unmarkText() {
        keyForwarder.markedTextStorage = NSMutableAttributedString()
    }

    func selectedRange() -> NSRange { NSRange(location: NSNotFound, length: 0) }
    func markedRange() -> NSRange {
        keyForwarder.markedTextStorage.length > 0
            ? NSRange(location: 0, length: keyForwarder.markedTextStorage.length)
            : NSRange(location: NSNotFound, length: 0)
    }
    func hasMarkedText() -> Bool { keyForwarder.markedTextStorage.length > 0 }
    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? { nil }
    func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        window?.convertToScreen(convert(NSRect(x: bounds.midX, y: bounds.midY, width: 1, height: 18), to: nil)) ?? .zero
    }
    func characterIndex(for point: NSPoint) -> Int { 0 }

    override func doCommand(by selector: Selector) {
        guard canControl else { return }
        keyForwarder.handleDoCommand(bridge: bridge, sessionId: sessionId, hostOs: hostOs, swapCmdCtrl: swapCmdCtrl)
    }

    // MARK: - NSDraggingDestination

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        canControl ? .copy : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard canControl else { return false }
        let urls = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] ?? []
        let paths = urls.filter(\.isFileURL).map(\.path)
        guard !paths.isEmpty else { return false }
        onRequestRemoteFocus?()
        let local = convert(sender.draggingLocation, from: nil)
        let dropPt: CGPoint? = CoherenceCropPlacement.mapLocalPointToHostNormalized(
            localPoint: local,
            canvasSize: bounds.size,
            windowRect: descriptor.bounds,
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            clamp: true
        ).map { CGPoint(x: Double($0.0) / 65535.0, y: Double($0.1) / 65535.0) }
        bridge?.sendFiles(
            sessionId: sessionId,
            paths: paths,
            coherenceWindowId: descriptor.windowId,
            dropPoint: dropPt
        )
        return true
    }
}

/// Custom draggable Coherence titlebar strip using native `NSWindow.performDrag(with:)`
/// so dragging a projected remote window moves smoothly in native WindowServer coordinates.
private final class CoherenceChromeBarView: NSView {
    private let focusDot = NSView()
    private let titleLabel = NSTextField(labelWithString: "")
    private let minButton = NSButton(title: "−", target: nil, action: nil)
    private let maxButton = NSButton(title: "□", target: nil, action: nil)
    private let closeButton = NSButton(title: "✕", target: nil, action: nil)
    private let bottomDivider = NSView()
    var onFocus: (() -> Void)?
    var onMinimize: (() -> Void)?
    var onToggleMaximize: (() -> Void)?
    var onClose: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.94).cgColor

        focusDot.wantsLayer = true
        focusDot.layer?.cornerRadius = 3.5
        focusDot.translatesAutoresizingMaskIntoConstraints = false

        titleLabel.font = .systemFont(ofSize: 11.5, weight: .semibold)
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.translatesAutoresizingMaskIntoConstraints = false

        bottomDivider.wantsLayer = true
        bottomDivider.layer?.backgroundColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
        bottomDivider.translatesAutoresizingMaskIntoConstraints = false

        for (btn, sel) in [
            (minButton, #selector(handleMinimize)),
            (maxButton, #selector(handleMaximize)),
            (closeButton, #selector(handleClose)),
        ] {
            btn.isBordered = false
            btn.font = .systemFont(ofSize: 11, weight: .medium)
            btn.target = self
            btn.action = sel
            btn.translatesAutoresizingMaskIntoConstraints = false
            addSubview(btn)
        }

        addSubview(focusDot)
        addSubview(titleLabel)
        addSubview(bottomDivider)
        NSLayoutConstraint.activate([
            focusDot.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            focusDot.centerYAnchor.constraint(equalTo: centerYAnchor),
            focusDot.widthAnchor.constraint(equalToConstant: 7),
            focusDot.heightAnchor.constraint(equalToConstant: 7),

            titleLabel.leadingAnchor.constraint(equalTo: focusDot.trailingAnchor, constant: 6),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: minButton.leadingAnchor, constant: -8),

            closeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            closeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            closeButton.widthAnchor.constraint(equalToConstant: 20),

            maxButton.trailingAnchor.constraint(equalTo: closeButton.leadingAnchor, constant: -2),
            maxButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            maxButton.widthAnchor.constraint(equalToConstant: 20),

            minButton.trailingAnchor.constraint(equalTo: maxButton.leadingAnchor, constant: -2),
            minButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            minButton.widthAnchor.constraint(equalToConstant: 20),

            bottomDivider.leadingAnchor.constraint(equalTo: leadingAnchor),
            bottomDivider.trailingAnchor.constraint(equalTo: trailingAnchor),
            bottomDivider.bottomAnchor.constraint(equalTo: bottomAnchor),
            bottomDivider.heightAnchor.constraint(equalToConstant: 1),
        ])
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    func update(title: String, focused: Bool, maximized: Bool, canControl: Bool) {
        titleLabel.stringValue = title
        focusDot.layer?.backgroundColor = (focused ? NSColor.systemGreen : NSColor.tertiaryLabelColor).cgColor
        maxButton.title = maximized ? "❐" : "□"
        minButton.isHidden = !canControl
        maxButton.isHidden = !canControl
        closeButton.isHidden = !canControl
    }

    override func mouseDown(with event: NSEvent) {
        onFocus?()
        if event.clickCount == 2 {
            onToggleMaximize?()
            return
        }
        window?.performDrag(with: event)
    }

    @objc private func handleMinimize() { onMinimize?() }
    @objc private func handleMaximize() { onToggleMaximize?() }
    @objc private func handleClose() { onClose?() }
}

/// Manages native borderless `NSWindow` instances projecting live remote Coherence windows.
/// Zero windows and zero GPU resources are retained when Coherence Mode is off.
@MainActor
public final class CoherenceWindowManager: NSObject, NSWindowDelegate {
    private struct ProjectedEntry {
        let window: CoherenceProjectedWindow
        let chromeBar: CoherenceChromeBarView?
        let cropView: CoherenceCropSurfaceView
        var descriptor: CoherenceWindowDescriptor
        var projectionScale: CGFloat
        var lastResizeSyncAt: Date
        var suppressHostBoundsUntil: Date
        var isHiddenMinimized: Bool
    }

    public static let chromeHeight: CGFloat = 28
    private static let resizeThrottleInterval: TimeInterval = 0.033
    private static let hostBoundsSuppressWindow: TimeInterval = 0.4

    private weak var bridge: EngineBridge?
    private var sessionId: UInt64 = 0
    private var hostOs: HostOS = .macos
    private var canControl: Bool = true
    private var swapCmdCtrl: Bool = false
    private var onExitCoherence: (() -> Void)?

    private var screenWidth: Int = 2560
    private var screenHeight: Int = 1440
    private var entries: [UInt64: ProjectedEntry] = [:]
    private var isSyncingFromHost = false
    private var lastFocusedWindowId: UInt64?

    private let cropLock = NSLock()
    private nonisolated(unsafe) var activeRenderers: [CropVideoRendererBox] = []
    private nonisolated(unsafe) var cachedFrame: (buffer: CVPixelBuffer, isHdr: Bool)?

    private static func borderColor(forFocused focused: Bool) -> CGColor {
        focused
            ? NSColor.controlAccentColor.withAlphaComponent(0.65).cgColor
            : NSColor.separatorColor.withAlphaComponent(0.55).cgColor
    }

    public func configure(
        bridge: EngineBridge,
        sessionId: UInt64,
        hostOs: HostOS = .macos,
        canControl: Bool = true,
        swapCmdCtrl: Bool = false,
        onExitCoherence: (() -> Void)? = nil
    ) {
        self.bridge = bridge
        self.sessionId = sessionId
        self.hostOs = hostOs
        self.canControl = canControl
        self.swapCmdCtrl = swapCmdCtrl
        self.onExitCoherence = onExitCoherence

        for (wid, entry) in entries {
            entry.cropView.bridge = bridge
            entry.cropView.sessionId = sessionId
            entry.cropView.hostOs = hostOs
            entry.cropView.canControl = canControl
            entry.cropView.swapCmdCtrl = swapCmdCtrl
            entry.cropView.onExitCoherence = onExitCoherence
            entry.chromeBar?.update(
                title: entry.descriptor.title.isEmpty ? entry.descriptor.appName : entry.descriptor.title,
                focused: entry.descriptor.isFocused,
                maximized: entry.descriptor.state == .maximized,
                canControl: canControl
            )
            entries[wid] = entry
        }
    }

    public func syncSnapshot(_ state: CoherenceState?) {
        guard let state, !state.isFixtureStage else {
            teardownAll()
            return
        }
        isSyncingFromHost = true
        defer { isSyncingFromHost = false }

        screenWidth = max(1, state.screenWidth)
        screenHeight = max(1, state.screenHeight)

        let visibleTopLevel = state.windows.filter {
            !$0.isPopup && $0.state != .minimized && $0.bounds.width > 0 && $0.bounds.height > 0
        }
        let visibleTopLevelIds = Set(visibleTopLevel.map(\.windowId))
        let visibleTopLevelPids = Set(visibleTopLevel.map(\.pid).filter { $0 != 0 })

        let projectable = state.windows.prefix(32).filter {
            CoherenceCropPlacement.shouldProjectWindow(
                $0,
                screenWidth: screenWidth,
                screenHeight: screenHeight,
                visibleTopLevelIds: visibleTopLevelIds,
                visibleTopLevelPids: visibleTopLevelPids
            )
        }
        let projectableIds = Set(projectable.map(\.windowId))
        let minimizedById = Dictionary(
            uniqueKeysWithValues: state.windows
                .filter { !$0.isPopup && $0.state == .minimized }
                .map { ($0.windowId, $0) }
        )

        for staleId in Array(entries.keys) where !projectableIds.contains(staleId) {
            if let minDesc = minimizedById[staleId], var existing = entries[staleId] {
                existing.descriptor = minDesc
                existing.isHiddenMinimized = true
                existing.window.orderOut(nil)
                entries[staleId] = existing
            } else if let stale = entries.removeValue(forKey: staleId) {
                stale.window.delegate = nil
                stale.window.orderOut(nil)
            }
        }

        let now = Date()
        let visibleFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let backingScale = NSScreen.main?.backingScaleFactor ?? 2.0
        let defaultScale = CoherenceCropPlacement.computeProjectionScale(
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            visibleFrame: visibleFrame,
            backingScale: backingScale
        )

        // Sync top-level windows first (back-to-front so frontmost orders last),
        // then popups (back-to-front) so popup windows resolve updated owner frames.
        let ordered = projectable.sorted { lhs, rhs in
            if lhs.isPopup != rhs.isPopup {
                return !lhs.isPopup && rhs.isPopup
            }
            return lhs.zOrder > rhs.zOrder
        }

        var newlyVisibleBoxes: [CropVideoRendererBox] = []
        for desc in ordered {
            if var existing = entries[desc.windowId] {
                let prevBounds = existing.descriptor.bounds
                let wasHidden = existing.isHiddenMinimized
                existing.descriptor = desc
                existing.isHiddenMinimized = false
                existing.cropView.descriptor = desc
                existing.cropView.screenWidth = screenWidth
                existing.cropView.screenHeight = screenHeight
                existing.cropView.canControl = canControl
                existing.cropView.hostOs = hostOs
                existing.cropView.swapCmdCtrl = swapCmdCtrl
                existing.window.contentView?.layer?.borderColor = Self.borderColor(forFocused: desc.isFocused)
                existing.chromeBar?.update(
                    title: desc.title.isEmpty ? desc.appName : desc.title,
                    focused: desc.isFocused,
                    maximized: desc.state == .maximized,
                    canControl: canControl
                )

                if wasHidden {
                    existing.window.orderFront(nil)
                    newlyVisibleBoxes.append(existing.cropView.rendererBox)
                }

                if now >= existing.suppressHostBoundsUntil {
                    if desc.isPopup {
                        let rect = projectedFrame(
                            for: desc,
                            scale: existing.projectionScale,
                            visibleFrame: visibleFrame
                        )
                        if rect != existing.window.frame {
                            existing.window.setFrame(rect, display: true)
                        }
                    } else if prevBounds.width != desc.bounds.width || prevBounds.height != desc.bounds.height {
                        let chromeH: CGFloat = Self.chromeHeight
                        let newW = max(120, CGFloat(desc.bounds.width) * existing.projectionScale)
                        let newH = max(80, CGFloat(desc.bounds.height) * existing.projectionScale) + chromeH
                        let oldFrame = existing.window.frame
                        let nextFrame = NSRect(
                            x: oldFrame.minX,
                            y: oldFrame.maxY - newH,
                            width: newW,
                            height: newH
                        )
                        existing.window.setFrame(nextFrame, display: true)
                    }
                }

                existing.cropView.updateCropFrame()
                entries[desc.windowId] = existing
            } else {
                let entry = createProjectedWindow(
                    for: desc,
                    scale: defaultScale,
                    visibleFrame: visibleFrame
                )
                entries[desc.windowId] = entry
                newlyVisibleBoxes.append(entry.cropView.rendererBox)
            }
        }

        let nextFocusedId = projectable.first(where: { !$0.isPopup && $0.isFocused })?.windowId
        if let nextFocusedId, nextFocusedId != lastFocusedWindowId {
            for desc in ordered where !desc.isPopup && desc.windowId != nextFocusedId {
                if let entry = entries[desc.windowId], !entry.isHiddenMinimized {
                    entry.window.orderFront(nil)
                }
            }
            if let focusedEntry = entries[nextFocusedId], !focusedEntry.isHiddenMinimized {
                if NSApp.isActive {
                    focusedEntry.window.makeKeyAndOrderFront(nil)
                    focusedEntry.window.makeFirstResponder(focusedEntry.cropView)
                } else {
                    focusedEntry.window.orderFront(nil)
                }
            }
        }
        lastFocusedWindowId = nextFocusedId

        refreshActiveCropViewSnapshot()
        if !newlyVisibleBoxes.isEmpty {
            replayCachedFrame(to: newlyVisibleBoxes)
        }
    }

    public func bringWindowToFront(_ windowId: UInt64) {
        guard var entry = entries[windowId] else { return }
        if entry.isHiddenMinimized {
            entry.isHiddenMinimized = false
            entries[windowId] = entry
            replayCachedFrame(to: [entry.cropView.rendererBox])
        }
        entry.window.makeKeyAndOrderFront(nil)
        entry.window.makeFirstResponder(entry.cropView)
    }

    private func projectedFrame(
        for desc: CoherenceWindowDescriptor,
        scale: CGFloat,
        visibleFrame: CGRect
    ) -> NSRect {
        let chromeH: CGFloat = desc.isPopup ? 0 : Self.chromeHeight
        let w = max(desc.isPopup ? 40 : 120, min(visibleFrame.width * 0.9, CGFloat(desc.bounds.width) * scale))
        let h = max(desc.isPopup ? 30 : 80, min(visibleFrame.height * 0.9, CGFloat(desc.bounds.height) * scale)) + chromeH

        // Popups stay anchored relative to their moved local owner window.
        if desc.isPopup,
           let ownerEntry = ownerEntry(for: desc),
           !ownerEntry.isHiddenMinimized {
            let ownerContent = ownerEntry.window.contentRect(forFrameRect: ownerEntry.window.frame)
            let ownerTopLeftX = ownerContent.minX
            let ownerTopLeftY = ownerContent.maxY - Self.chromeHeight
            let s = ownerEntry.projectionScale
            let rawX = ownerTopLeftX + CGFloat(desc.bounds.x - ownerEntry.descriptor.bounds.x) * s
            let popupTopY = ownerTopLeftY - CGFloat(desc.bounds.y - ownerEntry.descriptor.bounds.y) * s
            let clampedX = min(max(visibleFrame.minX, rawX), max(visibleFrame.minX, visibleFrame.maxX - w))
            let clampedY = min(max(visibleFrame.minY, popupTopY - h), max(visibleFrame.minY, visibleFrame.maxY - h))
            return NSRect(x: clampedX, y: clampedY, width: w, height: h)
        }

        // Map top-level host position cleanly inside the local visible frame.
        let topOffset = max(0, CGFloat(desc.bounds.y)) * scale
        let leftOffset = max(0, CGFloat(desc.bounds.x)) * scale
        let x = min(max(visibleFrame.minX, visibleFrame.minX + leftOffset), max(visibleFrame.minX, visibleFrame.maxX - w))
        let y = max(visibleFrame.minY, visibleFrame.maxY - topOffset - h)
        return NSRect(x: x, y: y, width: w, height: h)
    }

    private func ownerEntry(for popup: CoherenceWindowDescriptor) -> ProjectedEntry? {
        if let oid = popup.ownerId, let match = entries[oid], !match.descriptor.isPopup {
            return match
        }
        if popup.pid != 0,
           let match = entries.values.first(where: { !$0.descriptor.isPopup && $0.descriptor.pid == popup.pid }) {
            return match
        }
        return nil
    }

    private func refreshActiveCropViewSnapshot() {
        let renderers = entries.values.filter { !$0.isHiddenMinimized }.map(\.cropView.rendererBox)
        cropLock.lock()
        activeRenderers = renderers
        cropLock.unlock()
    }

    private func replayCachedFrame(to boxes: [CropVideoRendererBox]) {
        cropLock.lock()
        let cached = cachedFrame
        cropLock.unlock()
        guard let cached else { return }
        for box in boxes {
            box.present(pixelBuffer: cached.buffer, isHdr: cached.isHdr)
        }
    }

    /// Thread-safe zero-copy fan-out invoked directly from `OffMainVideoPresenter`'s `.userInteractive`
    /// serial queue so dragging any projected `NSWindow` NEVER drops frames.
    public nonisolated func broadcastFrame(_ pixelBuffer: CVPixelBuffer, isHdr: Bool) {
        cropLock.lock()
        cachedFrame = (pixelBuffer, isHdr)
        let renderers = activeRenderers
        cropLock.unlock()
        for box in renderers {
            box.present(pixelBuffer: pixelBuffer, isHdr: isHdr)
        }
    }

    public func teardownAll() {
        for entry in entries.values {
            entry.window.delegate = nil
            entry.window.orderOut(nil)
        }
        entries.removeAll()
        lastFocusedWindowId = nil
        cropLock.lock()
        activeRenderers = []
        cachedFrame = nil
        cropLock.unlock()
    }

    private func requestRemoteFocus(_ windowId: UInt64) {
        guard canControl else { return }
        bridge?.sendCoherenceCommand(
            sessionId: sessionId,
            command: ["type": "focus_window", "window_id": windowId]
        )
    }

    private func createProjectedWindow(
        for desc: CoherenceWindowDescriptor,
        scale: CGFloat,
        visibleFrame: CGRect
    ) -> ProjectedEntry {
        let rect = projectedFrame(for: desc, scale: scale, visibleFrame: visibleFrame)
        let styleMask: NSWindow.StyleMask = desc.isPopup ? [.borderless] : [.borderless, .resizable]
        let win = CoherenceProjectedWindow(
            contentRect: rect,
            styleMask: styleMask,
            isPopupWindow: desc.isPopup
        )
        win.isOpaque = false
        win.backgroundColor = .clear
        win.hasShadow = true
        win.level = desc.isPopup ? .floating : .normal
        win.delegate = self

        let container = NSView(frame: NSRect(origin: .zero, size: rect.size))
        container.wantsLayer = true
        container.layer?.cornerRadius = desc.isPopup ? 8 : 10
        container.layer?.masksToBounds = true
        container.layer?.borderWidth = 1.0
        container.layer?.borderColor = Self.borderColor(forFocused: desc.isFocused)

        let cropView = CoherenceCropSurfaceView(
            descriptor: desc,
            screenWidth: screenWidth,
            screenHeight: screenHeight
        )
        cropView.bridge = bridge
        cropView.sessionId = sessionId
        cropView.hostOs = hostOs
        cropView.canControl = canControl
        cropView.swapCmdCtrl = swapCmdCtrl
        cropView.onRequestRemoteFocus = { [weak self] in
            self?.requestRemoteFocus(desc.windowId)
        }
        cropView.onExitCoherence = onExitCoherence
        cropView.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(cropView)

        var chromeBar: CoherenceChromeBarView?
        if !desc.isPopup {
            let bar = CoherenceChromeBarView(frame: .zero)
            bar.translatesAutoresizingMaskIntoConstraints = false
            bar.update(
                title: desc.title.isEmpty ? desc.appName : desc.title,
                focused: desc.isFocused,
                maximized: desc.state == .maximized,
                canControl: canControl
            )
            let wid = desc.windowId
            bar.onFocus = { [weak self] in
                guard let self else { return }
                self.requestRemoteFocus(wid)
                win.makeKeyAndOrderFront(nil)
                win.makeFirstResponder(cropView)
            }
            bar.onMinimize = { [weak self] in
                guard let self, self.canControl else { return }
                self.bridge?.sendCoherenceCommand(
                    sessionId: self.sessionId,
                    command: ["type": "set_window_state", "window_id": wid, "state": "minimized"]
                )
            }
            bar.onToggleMaximize = { [weak self] in
                guard let self, self.canControl, let entry = self.entries[wid] else { return }
                let nextState = entry.descriptor.state == .maximized ? "normal" : "maximized"
                self.bridge?.sendCoherenceCommand(
                    sessionId: self.sessionId,
                    command: ["type": "set_window_state", "window_id": wid, "state": nextState]
                )
            }
            bar.onClose = { [weak self] in
                guard let self, self.canControl else { return }
                self.bridge?.sendCoherenceCommand(
                    sessionId: self.sessionId,
                    command: ["type": "close_window", "window_id": wid]
                )
            }
            container.addSubview(bar)
            NSLayoutConstraint.activate([
                bar.topAnchor.constraint(equalTo: container.topAnchor),
                bar.leadingAnchor.constraint(equalTo: container.leadingAnchor),
                bar.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                bar.heightAnchor.constraint(equalToConstant: Self.chromeHeight),
                cropView.topAnchor.constraint(equalTo: bar.bottomAnchor),
                cropView.leadingAnchor.constraint(equalTo: container.leadingAnchor),
                cropView.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                cropView.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            ])
            chromeBar = bar
        } else {
            NSLayoutConstraint.activate([
                cropView.topAnchor.constraint(equalTo: container.topAnchor),
                cropView.leadingAnchor.constraint(equalTo: container.leadingAnchor),
                cropView.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                cropView.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            ])
        }

        win.contentView = container
        container.layoutSubtreeIfNeeded()
        cropView.updateCropFrame()
        if desc.isFocused && NSApp.isActive {
            win.makeKeyAndOrderFront(nil)
            win.makeFirstResponder(cropView)
        } else {
            win.orderFront(nil)
        }
        return ProjectedEntry(
            window: win,
            chromeBar: chromeBar,
            cropView: cropView,
            descriptor: desc,
            projectionScale: scale,
            lastResizeSyncAt: .distantPast,
            suppressHostBoundsUntil: .distantPast,
            isHiddenMinimized: false
        )
    }

    public func windowDidBecomeKey(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let match = entries.first(where: { $0.value.window === win }) else {
            return
        }
        requestRemoteFocus(match.key)
        win.makeFirstResponder(match.value.cropView)
    }

    public func windowDidResize(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let wid = entries.first(where: { $0.value.window === win })?.key,
              var entry = entries[wid],
              !entry.descriptor.isPopup else {
            return
        }
        let now = Date()
        guard now.timeIntervalSince(entry.lastResizeSyncAt) >= Self.resizeThrottleInterval else { return }
        entry.lastResizeSyncAt = now
        entry.suppressHostBoundsUntil = now.addingTimeInterval(Self.hostBoundsSuppressWindow)
        entries[wid] = entry

        guard canControl else { return }
        let scale = max(0.25, entry.projectionScale)
        let hostH = max(80, Int(((win.frame.height - Self.chromeHeight) / scale).rounded()))
        let hostW = max(120, Int((win.frame.width / scale).rounded()))
        bridge?.sendCoherenceCommand(
            sessionId: sessionId,
            command: [
                "type": "move_resize_window",
                "window_id": wid,
                "bounds": [
                    "x": entry.descriptor.bounds.x,
                    "y": entry.descriptor.bounds.y,
                    "width": hostW,
                    "height": hostH,
                ],
            ]
        )
    }
}
