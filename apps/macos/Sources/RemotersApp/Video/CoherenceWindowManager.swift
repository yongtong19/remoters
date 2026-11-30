import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import CRemotersDesktop
import Observation
import QuartzCore
import SwiftUI

public struct CoherenceResizeEdge: OptionSet, Equatable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }

    public static let left = CoherenceResizeEdge(rawValue: 1 << 0)
    public static let right = CoherenceResizeEdge(rawValue: 1 << 1)
    public static let top = CoherenceResizeEdge(rawValue: 1 << 2)
    public static let bottom = CoherenceResizeEdge(rawValue: 1 << 3)
}

/// Pure crop placement, HiDPI projection scale, window frame/resize math, and input coordinate
/// mapping for projecting remote Coherence windows from either an Atlas frame or a shared
/// `screenWidth x screenHeight` remote desktop frame into local macOS `NSWindow` surfaces.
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

    /// Computes video display crop placement using `descriptor.atlasRect` inside `(atlasWidth, atlasHeight)`
    /// when Atlas mode is active, falling back to `descriptor.bounds` inside `(screenWidth, screenHeight)`.
    public static func computeVideoCrop(
        descriptor: CoherenceWindowDescriptor,
        screenWidth: Int,
        screenHeight: Int,
        atlasWidth: Int?,
        atlasHeight: Int?,
        canvasWidth: CGFloat,
        canvasHeight: CGFloat
    ) -> CoherenceCropPlacement? {
        if let atlasRect = descriptor.atlasRect,
           let aw = atlasWidth, aw > 0,
           let ah = atlasHeight, ah > 0 {
            return compute(
                windowRect: atlasRect,
                screenWidth: aw,
                screenHeight: ah,
                canvasWidth: canvasWidth,
                canvasHeight: canvasHeight
            )
        }
        return compute(
            windowRect: descriptor.bounds,
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            canvasWidth: canvasWidth,
            canvasHeight: canvasHeight
        )
    }

    /// Maps an AppKit view-local point (`bounds` bottom-left origin) into full-desktop normalized
    /// host coordinates `0...65535` (top-left origin).
    ///
    /// **CRITICAL**: Always pass `descriptor.bounds` and `(screenWidth, screenHeight)` — NEVER
    /// `atlasRect` — because host pointer/scroll/drop injection operates in host desktop coordinates.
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
        let ux = UInt16((min(1.0, max(0.0, nx)) * 65535.0).rounded())
        let uy = UInt16((min(1.0, max(0.0, ny)) * 65535.0).rounded())
        return (ux, uy)
    }

    /// Returns `true` when `localPoint` (AppKit bottom-left view coordinates) falls inside the
    /// remote app's top titlebar drag area, excluding top-right `− □ ✕` caption buttons.
    public static func isInNativeTitlebarDragZone(
        localPoint: CGPoint,
        canvasSize: CGSize,
        titlebarHeight: CGFloat = 34,
        rightButtonsInset: CGFloat = 140
    ) -> Bool {
        guard canvasSize.width > 0, canvasSize.height > 0 else { return false }
        let minY = max(0, canvasSize.height - titlebarHeight)
        let maxX = max(0, canvasSize.width - rightButtonsInset)
        return localPoint.y >= minY
            && localPoint.y <= canvasSize.height
            && localPoint.x >= 0
            && localPoint.x < maxX
    }

    /// Computes a local macOS frame for a maximized remote window that fills `visibleFrame`
    /// while leaving clearance above the floating bottom Coherence Dock.
    public static func computeMaximizedLocalFrame(
        visibleFrame: CGRect,
        dockClearance: CGFloat = 68
    ) -> NSRect {
        NSRect(
            x: visibleFrame.minX + 6,
            y: visibleFrame.minY + dockClearance,
            width: max(200, visibleFrame.width - 12),
            height: max(160, visibleFrame.height - dockClearance - 6)
        )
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

    /// Computes the local macOS `NSWindow` frame for a projected top-level window given host
    /// `bounds`, projection `scale`, `visibleFrame`, and `chromeHeight` (0 for native single-titlebar).
    public static func computeTopLevelWindowFrame(
        bounds: CoherenceWindowRect,
        scale: CGFloat,
        visibleFrame: CGRect,
        chromeHeight: CGFloat = 0
    ) -> CGRect {
        let w = max(120, min(visibleFrame.width * 0.9, CGFloat(bounds.width) * scale))
        let h = max(80, min(visibleFrame.height * 0.9, CGFloat(bounds.height) * scale)) + chromeHeight
        let topOffset = max(0, CGFloat(bounds.y)) * scale
        let leftOffset = max(0, CGFloat(bounds.x)) * scale
        let x = min(max(visibleFrame.minX, visibleFrame.minX + leftOffset), max(visibleFrame.minX, visibleFrame.maxX - w))
        let y = max(visibleFrame.minY, visibleFrame.maxY - topOffset - h)
        return CGRect(x: x, y: y, width: w, height: h)
    }

    /// Computes which edge or corner resize zone `localPoint` (AppKit bottom-left view coordinates)
    /// falls inside on a projected top-level window.
    public static func hitTestResizeEdge(
        localPoint: CGPoint,
        canvasSize: CGSize,
        edgeThickness: CGFloat = 7,
        cornerSize: CGFloat = 15,
        topRightCornerSize: CGFloat = 6,
        topCenterExclusionWidth: CGFloat = 148,
        topRightCaptionInset: CGFloat = 140
    ) -> CoherenceResizeEdge {
        let w = canvasSize.width
        let h = canvasSize.height
        guard w > cornerSize * 2, h > cornerSize * 2,
              localPoint.x >= 0, localPoint.x <= w,
              localPoint.y >= 0, localPoint.y <= h else {
            return []
        }
        let x = localPoint.x
        let y = localPoint.y

        if x <= cornerSize && y <= cornerSize { return [.left, .bottom] }
        if x >= w - cornerSize && y <= cornerSize { return [.right, .bottom] }
        if x <= cornerSize && y >= h - cornerSize { return [.left, .top] }
        if x >= w - topRightCornerSize && y >= h - topRightCornerSize { return [.right, .top] }

        let inCaptionBand = y >= h - 34 && x >= w - topRightCaptionInset
        if x <= edgeThickness { return .left }
        if x >= w - edgeThickness && !inCaptionBand { return .right }
        if y <= edgeThickness { return .bottom }
        if y >= h - edgeThickness {
            let inTopCenterPill = abs(x - w * 0.5) <= topCenterExclusionWidth * 0.5
            let inTopRightCaption = x >= w - topRightCaptionInset && x < w - topRightCornerSize
            if !inTopCenterPill && !inTopRightCaption {
                return .top
            }
        }
        return []
    }

    /// Computes a smooth local macOS frame resize anchored cleanly on the opposite edge/corner.
    public static func computeLocalResizedFrame(
        startFrame: NSRect,
        edge: CoherenceResizeEdge,
        deltaScreen: CGSize,
        minSize: CGSize = CGSize(width: 260, height: 180),
        maxSize: CGSize? = nil
    ) -> NSRect {
        guard !edge.isEmpty else { return startFrame }
        var minX = startFrame.minX
        var maxX = startFrame.maxX
        var minY = startFrame.minY
        var maxY = startFrame.maxY

        let minW = max(120, minSize.width)
        let minH = max(80, minSize.height)
        let maxW = maxSize.map { max(minW, $0.width) } ?? CGFloat.greatestFiniteMagnitude
        let maxH = maxSize.map { max(minH, $0.height) } ?? CGFloat.greatestFiniteMagnitude

        if edge.contains(.left) {
            let proposed = maxX - (minX + deltaScreen.width)
            let clamped = min(maxW, max(minW, proposed))
            minX = maxX - clamped
        } else if edge.contains(.right) {
            let proposed = (maxX + deltaScreen.width) - minX
            let clamped = min(maxW, max(minW, proposed))
            maxX = minX + clamped
        }

        if edge.contains(.bottom) {
            let proposed = maxY - (minY + deltaScreen.height)
            let clamped = min(maxH, max(minH, proposed))
            minY = maxY - clamped
        } else if edge.contains(.top) {
            let proposed = (maxY + deltaScreen.height) - minY
            let clamped = min(maxH, max(minH, proposed))
            maxY = minY + clamped
        }

        return NSRect(x: minX, y: minY, width: maxX - minX, height: maxY - minY)
    }

    /// Computes the host `move_resize_window` bounds corresponding to a resized local `NSWindow`.
    public static func computeResizedHostBounds(
        localFrameSize: CGSize,
        scale: CGFloat,
        originX: Int,
        originY: Int,
        chromeHeight: CGFloat = 0,
        screenWidth: Int = 0,
        screenHeight: Int = 0
    ) -> CoherenceWindowRect {
        let safeScale = max(0.25, scale)
        var hostW = max(120, Int((localFrameSize.width / safeScale).rounded()))
        var hostH = max(80, Int(((localFrameSize.height - chromeHeight) / safeScale).rounded()))
        var x = originX
        var y = originY
        if screenWidth > 0 && screenHeight > 0 {
            hostW = min(hostW, max(120, screenWidth))
            hostH = min(hostH, max(80, screenHeight))
            x = max(0, min(x, screenWidth - hostW))
            y = max(0, min(y, screenHeight - hostH))
        }
        return CoherenceWindowRect(x: x, y: y, width: hostW, height: hostH)
    }

    /// Applies host-side `bounds` deltas (from native Windows titlebar drags or edge resizes)
    /// to the current local macOS `NSWindow` frame so native dragging moves smoothly on macOS too.
    public static func applyHostDeltaToLocalFrame(
        currentFrame: NSRect,
        prevBounds: CoherenceWindowRect,
        nextBounds: CoherenceWindowRect,
        scale: CGFloat,
        desktopBounds: CGRect,
        chromeHeight: CGFloat = 0
    ) -> NSRect {
        let safeScale = max(0.25, scale)
        let dx = CGFloat(nextBounds.x - prevBounds.x) * safeScale
        let dy = -CGFloat(nextBounds.y - prevBounds.y) * safeScale
        let newW = (prevBounds.width != nextBounds.width)
            ? max(120, CGFloat(nextBounds.width) * safeScale)
            : currentFrame.width
        let newH = (prevBounds.height != nextBounds.height)
            ? max(80, CGFloat(nextBounds.height) * safeScale) + chromeHeight
            : currentFrame.height
        let rawX = currentFrame.minX + dx
        let rawY = (currentFrame.maxY + dy) - newH
        guard desktopBounds.width > 0, desktopBounds.height > 0 else {
            return NSRect(x: rawX, y: rawY, width: newW, height: newH)
        }
        let minVisibleX = min(newW, 80)
        let minVisibleTop = min(newH, 48)
        let minX = desktopBounds.minX - newW + minVisibleX
        let maxX = max(minX, desktopBounds.maxX - minVisibleX)
        let minY = desktopBounds.minY - newH + minVisibleTop
        let maxY = max(minY, desktopBounds.maxY - newH)
        let clampedX = min(max(minX, rawX), maxX)
        let clampedY = min(max(minY, rawY), maxY)
        return NSRect(x: clampedX, y: clampedY, width: newW, height: newH)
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

/// Sleek floating non-activating `NSPanel` for the Coherence Dock capsule and Apps popover.
public final class CoherenceDockPanel: NSPanel {
    public init(contentRect: NSRect) {
        super.init(
            contentRect: contentRect,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        level = .floating
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        isMovableByWindowBackground = true
        hidesOnDeactivate = false
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
    }

    public override var canBecomeKey: Bool { true }
    public override var canBecomeMain: Bool { false }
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
/// crops using Atlas coordinates when available, and forwards pointer, scroll, keyboard, IME text,
/// and file drops directly to the remote window in host desktop coordinates.
private final class CoherenceCropSurfaceView: NSView, @preconcurrency NSTextInputClient {
    private let clipLayer = CALayer()
    private let displayLayer = AVSampleBufferDisplayLayer()
    private let keyForwarder = RemoteKeyboardForwarder()
    private var trackingAreaRef: NSTrackingArea?
    private var remoteLeftButtonDown = false
    private var pendingTitlebarDrag: (downEvent: NSEvent, startPoint: CGPoint, hostPoint: (UInt16, UInt16))?
    private var deferredClickGeneration: UInt64 = 0
    private var waitingForFocusClick: Bool = false
    private var queuedUpDuringFocusWait: (UInt16, UInt16)?
    private var hoverResizeEdge: CoherenceResizeEdge = []
    private var activeResize: (edge: CoherenceResizeEdge, startScreenPoint: NSPoint, startFrame: NSRect)?
    private var pointerInside: Bool = false
    let rendererBox: CropVideoRendererBox

    var descriptor: CoherenceWindowDescriptor
    var screenWidth: Int
    var screenHeight: Int
    var atlasWidth: Int?
    var atlasHeight: Int?

    weak var bridge: EngineBridge?
    var sessionId: UInt64 = 0
    var hostOs: HostOS = .macos
    var canControl: Bool = true
    var swapCmdCtrl: Bool = false
    var remoteCursor: RemoteCursorPayload = .arrow {
        didSet {
            guard oldValue != remoteCursor else { return }
            applyRemoteCursorIfActive()
        }
    }
    var onRequestRemoteFocus: (() -> Void)?
    var onLiveResizeFrame: ((NSRect, Bool) -> Void)?
    var onExitCoherence: (() -> Void)?

    init(
        descriptor: CoherenceWindowDescriptor,
        screenWidth: Int,
        screenHeight: Int,
        atlasWidth: Int?,
        atlasHeight: Int?
    ) {
        self.descriptor = descriptor
        self.screenWidth = screenWidth
        self.screenHeight = screenHeight
        self.atlasWidth = atlasWidth
        self.atlasHeight = atlasHeight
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
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .mouseEnteredAndExited, .cursorUpdate, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    private func cursor(for edge: CoherenceResizeEdge) -> NSCursor {
        let horiz = edge.contains(.left) || edge.contains(.right)
        let vert = edge.contains(.top) || edge.contains(.bottom)
        if horiz && vert {
            let isNwse = (edge.contains(.top) && edge.contains(.left))
                || (edge.contains(.bottom) && edge.contains(.right))
            if #available(macOS 15.0, *) {
                let pos: NSCursor.FrameResizePosition = {
                    switch (edge.contains(.top), edge.contains(.left)) {
                    case (true, true): return .topLeft
                    case (true, false): return .topRight
                    case (false, true): return .bottomLeft
                    case (false, false): return .bottomRight
                    }
                }()
                return NSCursor.frameResize(position: pos, directions: .all)
            }
            return RemoteCursorMapper.diagonalResizeCursor(nwse: isNwse)
        }
        if horiz { return .resizeLeftRight }
        if vert { return .resizeUpDown }
        return canControl && pointerInside ? currentRemoteCursor() : .arrow
    }

    private func currentRemoteCursor() -> NSCursor {
        let scale = RemoteCursorMapper.computeCustomCursorDrawScale(
            viewportSize: bounds.size,
            frameSize: CGSize(width: descriptor.bounds.width, height: descriptor.bounds.height),
            customWidth: remoteCursor.customWidth ?? 32,
            customHeight: remoteCursor.customHeight ?? 32
        )
        return RemoteCursorMapper.cursor(for: remoteCursor, drawScale: scale)
    }

    private func applyRemoteCursorIfActive() {
        guard hoverResizeEdge.isEmpty,
              activeResize == nil,
              pointerInside,
              canControl,
              HoverCursorCoordinator.shared.activeHoverCount == 0 else {
            return
        }
        currentRemoteCursor().set()
    }

    private func applyHoverCursor(for edge: CoherenceResizeEdge) {
        if edge.isEmpty {
            if !hoverResizeEdge.isEmpty {
                hoverResizeEdge = []
                if HoverCursorCoordinator.shared.activeHoverCount == 0 {
                    (canControl && pointerInside ? currentRemoteCursor() : .arrow).set()
                }
            }
            return
        }
        guard hoverResizeEdge != edge else { return }
        hoverResizeEdge = edge
        cursor(for: edge).set()
    }

    private func clearResizeHoverCursorIfNeeded() {
        if !hoverResizeEdge.isEmpty {
            hoverResizeEdge = []
            if HoverCursorCoordinator.shared.activeHoverCount == 0 {
                NSCursor.arrow.set()
            }
        }
    }

    override func cursorUpdate(with event: NSEvent) {
        if !hoverResizeEdge.isEmpty {
            cursor(for: hoverResizeEdge).set()
        } else if pointerInside && canControl && HoverCursorCoordinator.shared.activeHoverCount == 0 {
            currentRemoteCursor().set()
        } else {
            super.cursorUpdate(with: event)
        }
    }

    override func mouseEntered(with event: NSEvent) {
        super.mouseEntered(with: event)
        pointerInside = true
        applyRemoteCursorIfActive()
    }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok && canControl {
            NSEvent.isMouseCoalescingEnabled = false
        }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        remoteLeftButtonDown = false
        pendingTitlebarDrag = nil
        activeResize = nil
        pointerInside = false
        waitingForFocusClick = false
        queuedUpDuringFocusWait = nil
        deferredClickGeneration &+= 1
        clearResizeHoverCursorIfNeeded()
        NSEvent.isMouseCoalescingEnabled = true
        keyForwarder.resetState(bridge: bridge, sessionId: sessionId)
        return super.resignFirstResponder()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        if newWindow == nil {
            pointerInside = false
            clearResizeHoverCursorIfNeeded()
            activeResize = nil
            if HoverCursorCoordinator.shared.activeHoverCount == 0 {
                NSCursor.arrow.set()
            }
        }
        super.viewWillMove(toWindow: newWindow)
    }

    override func mouseExited(with event: NSEvent) {
        super.mouseExited(with: event)
        pointerInside = false
        if activeResize == nil {
            clearResizeHoverCursorIfNeeded()
            if HoverCursorCoordinator.shared.activeHoverCount == 0 {
                NSCursor.arrow.set()
            }
        }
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
        guard let crop = CoherenceCropPlacement.computeVideoCrop(
            descriptor: descriptor,
            screenWidth: screenWidth,
            screenHeight: screenHeight,
            atlasWidth: atlasWidth,
            atlasHeight: atlasHeight,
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

    /// Always maps pointer coordinates using host desktop `descriptor.bounds` inside
    /// `(screenWidth, screenHeight)` — NEVER `atlasRect`.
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
        pointerInside = true
        let local = convert(event.locationInWindow, from: nil)
        if !descriptor.isPopup {
            let edge = CoherenceCropPlacement.hitTestResizeEdge(localPoint: local, canvasSize: bounds.size)
            applyHoverCursor(for: edge)
            if !edge.isEmpty {
                return
            }
        }
        applyRemoteCursorIfActive()
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: false) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    override func mouseDragged(with event: NSEvent) {
        if let resize = activeResize, let win = window {
            let cur = NSEvent.mouseLocation
            let delta = CGSize(
                width: cur.x - resize.startScreenPoint.x,
                height: cur.y - resize.startScreenPoint.y
            )
            let nextFrame = CoherenceCropPlacement.computeLocalResizedFrame(
                startFrame: resize.startFrame,
                edge: resize.edge,
                deltaScreen: delta,
                minSize: win.minSize
            )
            win.setFrame(nextFrame, display: true)
            onLiveResizeFrame?(nextFrame, false)
            cursor(for: resize.edge).set()
            return
        }
        if let pending = pendingTitlebarDrag {
            let local = convert(event.locationInWindow, from: nil)
            if hypot(local.x - pending.startPoint.x, local.y - pending.startPoint.y) >= 4.0 {
                pendingTitlebarDrag = nil
                remoteLeftButtonDown = false
                window?.performDrag(with: pending.downEvent)
            }
            return
        }
        if waitingForFocusClick {
            return
        }
        guard remoteLeftButtonDown, canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    override func rightMouseDragged(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    override func otherMouseDragged(with event: NSEvent) {
        guard canControl, let (x, y) = normalizedPoint(for: event, clamp: true) else { return }
        bridge?.sendPointerMove(sessionId: sessionId, x: x, y: y)
    }

    private func activateSurfaceForInput() {
        window?.makeKeyAndOrderFront(nil)
        window?.makeFirstResponder(self)
        onRequestRemoteFocus?()
    }

    override func mouseDown(with event: NSEvent) {
        let wasFocusedOnHost = descriptor.isFocused
        activateSurfaceForInput()
        // Option + Left-Drag anywhere on a projected top-level window moves the native NSWindow
        // smoothly without stealing normal clicks on the remote app's native titlebar or controls.
        if !descriptor.isPopup,
           event.modifierFlags.intersection(.deviceIndependentFlagsMask).contains(.option) {
            pendingTitlebarDrag = nil
            remoteLeftButtonDown = false
            window?.performDrag(with: event)
            return
        }
        let local = convert(event.locationInWindow, from: nil)
        if !descriptor.isPopup, let win = window {
            let edge = CoherenceCropPlacement.hitTestResizeEdge(localPoint: local, canvasSize: bounds.size)
            if !edge.isEmpty {
                pendingTitlebarDrag = nil
                remoteLeftButtonDown = false
                activeResize = (edge: edge, startScreenPoint: NSEvent.mouseLocation, startFrame: win.frame)
                applyHoverCursor(for: edge)
                onLiveResizeFrame?(win.frame, false)
                return
            }
        }
        guard canControl, let pt = normalizedPoint(for: event, clamp: false) else { return }

        if !descriptor.isPopup,
           !event.modifierFlags.contains(.shift),
           CoherenceCropPlacement.isInNativeTitlebarDragZone(localPoint: local, canvasSize: bounds.size) {
            pendingTitlebarDrag = (downEvent: event, startPoint: local, hostPoint: pt)
            return
        }

        remoteLeftButtonDown = true
        NSEvent.isMouseCoalescingEnabled = false
        if !wasFocusedOnHost && !descriptor.isPopup {
            waitingForFocusClick = true
            queuedUpDuringFocusWait = nil
            deferredClickGeneration &+= 1
            let gen = deferredClickGeneration
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.030) { [weak self] in
                guard let self, self.deferredClickGeneration == gen, self.waitingForFocusClick else { return }
                self.waitingForFocusClick = false
                self.bridge?.sendPointerButton(
                    sessionId: self.sessionId,
                    x: pt.0,
                    y: pt.1,
                    button: UInt8(REMOTERS_MOUSE_LEFT),
                    down: true
                )
                if let upPt = self.queuedUpDuringFocusWait {
                    self.queuedUpDuringFocusWait = nil
                    self.remoteLeftButtonDown = false
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.012) { [weak self] in
                        guard let self else { return }
                        self.bridge?.sendPointerButton(
                            sessionId: self.sessionId,
                            x: upPt.0,
                            y: upPt.1,
                            button: UInt8(REMOTERS_MOUSE_LEFT),
                            down: false
                        )
                    }
                }
            }
        } else {
            bridge?.sendPointerButton(
                sessionId: sessionId,
                x: pt.0,
                y: pt.1,
                button: UInt8(REMOTERS_MOUSE_LEFT),
                down: true
            )
        }
    }

    override func mouseUp(with event: NSEvent) {
        if let resize = activeResize {
            activeResize = nil
            if let win = window {
                let cur = NSEvent.mouseLocation
                let delta = CGSize(
                    width: cur.x - resize.startScreenPoint.x,
                    height: cur.y - resize.startScreenPoint.y
                )
                let finalFrame = CoherenceCropPlacement.computeLocalResizedFrame(
                    startFrame: resize.startFrame,
                    edge: resize.edge,
                    deltaScreen: delta,
                    minSize: win.minSize
                )
                win.setFrame(finalFrame, display: true)
                onLiveResizeFrame?(finalFrame, true)
            }
            let local = convert(event.locationInWindow, from: nil)
            if !descriptor.isPopup {
                let edge = CoherenceCropPlacement.hitTestResizeEdge(localPoint: local, canvasSize: bounds.size)
                applyHoverCursor(for: edge)
            }
            return
        }
        if let pending = pendingTitlebarDrag {
            pendingTitlebarDrag = nil
            let delay: TimeInterval = descriptor.isFocused ? 0.0 : 0.030
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
                guard let self else { return }
                self.bridge?.sendPointerButton(
                    sessionId: self.sessionId,
                    x: pending.hostPoint.0,
                    y: pending.hostPoint.1,
                    button: UInt8(REMOTERS_MOUSE_LEFT),
                    down: true
                )
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.015) { [weak self] in
                    guard let self else { return }
                    self.bridge?.sendPointerButton(
                        sessionId: self.sessionId,
                        x: pending.hostPoint.0,
                        y: pending.hostPoint.1,
                        button: UInt8(REMOTERS_MOUSE_LEFT),
                        down: false
                    )
                }
            }
            return
        }
        if waitingForFocusClick {
            queuedUpDuringFocusWait = normalizedPoint(for: event, clamp: true)
            return
        }
        guard remoteLeftButtonDown else { return }
        remoteLeftButtonDown = false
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

/// Discoverable dual-tone drag grip pill anchored at the top-center edge of projected top-level
/// windows (`140 × 14pt` hit target, `48 × 5pt` capsule). Subtle when idle (`0.58` focused / `0.28`
/// unfocused) and `1.0` on hover, double-click toggles maximize, and never covers native tabs or `- □ ✕`.
private final class CoherenceHoverDragPillView: NSView {
    private let pillView = NSView()
    private var trackingAreaRef: NSTrackingArea?
    private var cursorPushed = false
    private var isWindowFocused = false
    private var isHovered = false
    var onFocus: (() -> Void)?
    var onToggleMaximize: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor.clear.cgColor

        pillView.wantsLayer = true
        pillView.layer?.cornerRadius = 2.5
        pillView.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.68).cgColor
        pillView.layer?.borderWidth = 1.0
        pillView.layer?.borderColor = NSColor.white.withAlphaComponent(0.70).cgColor
        pillView.alphaValue = restingAlpha
        pillView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(pillView)

        NSLayoutConstraint.activate([
            pillView.centerXAnchor.constraint(equalTo: centerXAnchor),
            pillView.topAnchor.constraint(equalTo: topAnchor, constant: 3),
            pillView.widthAnchor.constraint(equalToConstant: 48),
            pillView.heightAnchor.constraint(equalToConstant: 5),
        ])

        toolTip = "Drag window (or ⌥+Drag anywhere) · Double-click to maximize"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    private var restingAlpha: CGFloat {
        isWindowFocused ? 0.58 : 0.28
    }

    func setFocused(_ focused: Bool) {
        guard isWindowFocused != focused else { return }
        isWindowFocused = focused
        if !isHovered {
            pillView.animator().alphaValue = restingAlpha
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingAreaRef {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingAreaRef = area
    }

    override func mouseEntered(with event: NSEvent) {
        super.mouseEntered(with: event)
        isHovered = true
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.14
            pillView.animator().alphaValue = 1.0
        }
        if !cursorPushed {
            NSCursor.openHand.push()
            cursorPushed = true
        }
    }

    override func mouseExited(with event: NSEvent) {
        super.mouseExited(with: event)
        isHovered = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.18
            pillView.animator().alphaValue = restingAlpha
        }
        popCursorIfNeeded()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        if newWindow == nil {
            popCursorIfNeeded()
        }
        super.viewWillMove(toWindow: newWindow)
    }

    override func mouseDown(with event: NSEvent) {
        onFocus?()
        if event.clickCount == 2 {
            onToggleMaximize?()
            return
        }
        window?.performDrag(with: event)
    }

    private func popCursorIfNeeded() {
        guard cursorPushed else { return }
        cursorPushed = false
        NSCursor.pop()
    }
}

// MARK: - Floating Coherence Dock & Apps Popover

@MainActor
@Observable
private final class CoherenceDockModel {
    var windows: [CoherenceWindowDescriptor] = []
    var apps: [CoherenceAppEntry] = []
    var appsOpen: Bool = false
    var strings: L10nStrings = .en
    var themePreference: ThemePreference = .system
    var canControl: Bool = true
}

private struct CoherenceDockBarView: View {
    @Bindable var model: CoherenceDockModel
    @Environment(\.colorScheme) private var colorScheme

    let onToggleApps: () -> Void
    let onSelectWindow: (CoherenceWindowDescriptor) -> Void
    let onExitCoherence: () -> Void

    private var palette: AppPalette {
        AppPalette.resolved(for: colorScheme)
    }

    var body: some View {
        let p = palette
        let s = model.strings

        HStack(spacing: 7) {
            // Apps button
            Button(action: onToggleApps) {
                HStack(spacing: 5) {
                    Image(systemName: "square.grid.2x2")
                        .font(.system(size: 11.5, weight: .semibold))
                    Text(s.coherenceApps)
                        .font(.system(size: 11.5, weight: .semibold))
                        .lineLimit(1)
                }
                .foregroundStyle(model.appsOpen ? Color.white : p.ctaText)
                .padding(.horizontal, 11)
                .frame(height: 28)
                .background(model.appsOpen ? p.accent : p.ctaBg, in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(.hoverPrimary(shape: .capsule))

            Rectangle()
                .fill(p.hudDivider)
                .frame(width: 1, height: 16)

            // Running & minimized remote window pills
            if model.windows.isEmpty {
                Text(s.coherenceNoWindows)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(p.muted)
                    .padding(.horizontal, 8)
                    .lineLimit(1)
            } else {
                HStack(spacing: 5) {
                    ForEach(model.windows.prefix(6)) { win in
                        Button {
                            onSelectWindow(win)
                        } label: {
                            CoherenceDockWindowPillContent(window: win, palette: p)
                        }
                        .buttonStyle(.hoverSurface(shape: .capsule))
                        .help(win.title.isEmpty ? win.appName : win.title)
                    }
                }
            }

            Rectangle()
                .fill(p.hudDivider)
                .frame(width: 1, height: 16)

            // Full Desktop button
            Button(action: onExitCoherence) {
                HStack(spacing: 5) {
                    Image(systemName: "macwindow")
                        .font(.system(size: 11, weight: .medium))
                    Text(s.coherenceFullDesktop)
                        .font(.system(size: 11.5, weight: .medium))
                        .lineLimit(1)
                }
                .foregroundStyle(p.ink)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(
                    Capsule().fill(p.isDark ? Color.white.opacity(0.12) : Color(hex: 0x18181B, alpha: 0.075))
                )
                .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
                .contentShape(Capsule())
            }
            .buttonStyle(.hoverSurface(shape: .capsule))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(p.hudBg, in: Capsule())
        .overlay(Capsule().stroke(p.hudBorder, lineWidth: 1))
        .fixedSize()
        .preferredColorScheme(model.themePreference.preferredColorScheme)
    }
}

private struct CoherenceAppsPopoverView: View {
    @Bindable var model: CoherenceDockModel
    @Environment(\.colorScheme) private var colorScheme

    let onLaunchApp: (CoherenceAppEntry) -> Void
    let onClose: () -> Void

    private var palette: AppPalette {
        AppPalette.resolved(for: colorScheme)
    }

    var body: some View {
        let p = palette
        let s = model.strings

        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(s.coherenceRemoteApps)
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(p.ink)
                Spacer()
                Text("\(model.apps.count)")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(p.subtle)
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(p.subtle)
                        .frame(width: 18, height: 18)
                        .contentShape(Circle())
                }
                .buttonStyle(.hoverGhost(shape: .circle))
            }
            .padding(.horizontal, 8)
            .padding(.top, 4)

            Divider().overlay(p.hudDivider)

            if model.apps.isEmpty {
                Text(s.coherenceNoWindowsHint)
                    .font(.system(size: 11))
                    .foregroundStyle(p.muted)
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                ScrollView {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 6) {
                        ForEach(model.apps) { app in
                            Button {
                                onLaunchApp(app)
                            } label: {
                                HStack(spacing: 7) {
                                    Image(systemName: "app.dashed")
                                        .font(.system(size: 13))
                                        .foregroundStyle(p.accent)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(app.name)
                                            .font(.system(size: 11.5, weight: .medium))
                                            .foregroundStyle(p.ink)
                                            .lineLimit(1)
                                        Text(app.execHint)
                                            .font(.system(size: 9.5, design: .monospaced))
                                            .foregroundStyle(p.subtle)
                                            .lineLimit(1)
                                    }
                                    Spacer(minLength: 2)
                                }
                                .padding(.horizontal, 8)
                                .padding(.vertical, 6)
                                .background(p.hudCardBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                            }
                            .buttonStyle(.hoverSurface(shape: .roundedRect(7)))
                        }
                    }
                }
                .frame(maxHeight: 240)
            }
        }
        .padding(8)
        .frame(width: 380)
        .background(p.hudBg, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(p.hudBorder, lineWidth: 1))
        .preferredColorScheme(model.themePreference.preferredColorScheme)
    }
}

/// Manages native borderless `NSWindow` instances projecting live remote Coherence windows,
/// auto-hides the main Remote.rs window during live Coherence Mode, and presents the floating
/// glass `CoherenceDockPanel` + remote Apps launcher. Zero windows and zero GPU resources are
/// retained when Coherence Mode is off.
@MainActor
public final class CoherenceWindowManager: NSObject, NSWindowDelegate {
    private struct ProjectedEntry {
        let window: CoherenceProjectedWindow
        let dragPill: CoherenceHoverDragPillView?
        let cropView: CoherenceCropSurfaceView
        var descriptor: CoherenceWindowDescriptor
        var projectionScale: CGFloat
        var lastResizeSyncAt: Date
        var suppressHostBoundsUntil: Date
        var isHiddenMinimized: Bool
        var isLocallyResizing: Bool
        var preMaximizeFrame: NSRect?
    }

    /// Projected windows have NO redundant macOS titlebar chrome — Windows apps render their own
    /// native titlebar and window controls cleanly inside the borderless rounded surface.
    public static let chromeHeight: CGFloat = 0
    private static let resizeThrottleInterval: TimeInterval = 0.033
    private static let hostBoundsSuppressWindow: TimeInterval = 0.4

    private weak var bridge: EngineBridge?
    private weak var observedStore: AppStore?
    private var sessionId: UInt64 = 0
    private var hostOs: HostOS = .macos
    private var canControl: Bool = true
    private var swapCmdCtrl: Bool = false
    private var onExitCoherence: (() -> Void)?

    private var screenWidth: Int = 2560
    private var screenHeight: Int = 1440
    private var atlasWidth: Int?
    private var atlasHeight: Int?
    private var entries: [UInt64: ProjectedEntry] = [:]
    private var isSyncingFromHost = false
    private var lastFocusedWindowId: UInt64?
    private var isLiveCoherenceActive = false
    private var isObservingStore = false
    private var remoteCursor: RemoteCursorPayload = .arrow

    // Main window auto-hide & guaranteed restoration
    private weak var hiddenMainWindow: NSWindow?
    private var fullscreenExitObserver: NSObjectProtocol?

    // Floating Coherence Dock & Apps Popover
    private let dockModel = CoherenceDockModel()
    private var dockPanel: CoherenceDockPanel?
    private var dockHostingView: NSHostingView<CoherenceDockBarView>?
    private var dockVisualEffect: NSVisualEffectView?
    private var dockWasManuallyMoved = false
    private var appsPopoverPanel: CoherenceDockPanel?
    private var appsHostingView: NSHostingView<CoherenceAppsPopoverView>?

    private let cropLock = NSLock()
    private nonisolated(unsafe) var activeRenderers: [CropVideoRendererBox] = []
    private nonisolated(unsafe) var cachedFrame: (buffer: CVPixelBuffer, isHdr: Bool)?

    public var hasHiddenMainWindow: Bool { hiddenMainWindow != nil }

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
        store: AppStore? = nil,
        onExitCoherence: (() -> Void)? = nil
    ) {
        self.bridge = bridge
        self.sessionId = sessionId
        self.hostOs = hostOs
        self.canControl = canControl
        self.swapCmdCtrl = swapCmdCtrl
        if let store {
            self.observedStore = store
            self.dockModel.strings = store.strings
            self.dockModel.themePreference = store.themePreference
        }
        self.dockModel.canControl = canControl
        self.onExitCoherence = onExitCoherence

        for (wid, entry) in entries {
            entry.cropView.bridge = bridge
            entry.cropView.sessionId = sessionId
            entry.cropView.hostOs = hostOs
            entry.cropView.canControl = canControl
            entry.cropView.swapCmdCtrl = swapCmdCtrl
            entry.cropView.remoteCursor = remoteCursor
            entry.cropView.onExitCoherence = { [weak self] in
                self?.triggerExitCoherence()
            }
            entries[wid] = entry
        }
    }

    public func updateRemoteCursor(_ payload: RemoteCursorPayload) {
        guard remoteCursor != payload else { return }
        remoteCursor = payload
        for entry in entries.values {
            entry.cropView.remoteCursor = payload
        }
    }

    public func syncSnapshot(_ state: CoherenceState?) {
        guard let state, !state.isFixtureStage else {
            teardownAll()
            return
        }
        isLiveCoherenceActive = true
        isSyncingFromHost = true
        defer { isSyncingFromHost = false }

        screenWidth = max(1, state.screenWidth)
        screenHeight = max(1, state.screenHeight)
        atlasWidth = state.atlasWidth
        atlasHeight = state.atlasHeight

        ensureStoreObservationActive()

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
                let prevState = existing.descriptor.state
                let wasHidden = existing.isHiddenMinimized
                existing.descriptor = desc
                existing.isHiddenMinimized = false
                existing.cropView.descriptor = desc
                existing.cropView.screenWidth = screenWidth
                existing.cropView.screenHeight = screenHeight
                existing.cropView.atlasWidth = atlasWidth
                existing.cropView.atlasHeight = atlasHeight
                existing.cropView.canControl = canControl
                existing.cropView.hostOs = hostOs
                existing.cropView.swapCmdCtrl = swapCmdCtrl
                existing.window.contentView?.layer?.borderColor = Self.borderColor(forFocused: desc.isFocused)
                existing.dragPill?.setFocused(desc.isFocused)

                if wasHidden {
                    existing.window.orderFront(nil)
                    newlyVisibleBoxes.append(existing.cropView.rendererBox)
                }

                if !existing.isLocallyResizing && !existing.window.inLiveResize && now >= existing.suppressHostBoundsUntil {
                    if desc.isPopup {
                        let rect = projectedFrame(
                            for: desc,
                            scale: existing.projectionScale,
                            visibleFrame: visibleFrame
                        )
                        if rect != existing.window.frame {
                            existing.window.setFrame(rect, display: true)
                        }
                    } else if prevState != desc.state {
                        if desc.state == .maximized {
                            existing.preMaximizeFrame = existing.window.frame
                            let maxFrame = CoherenceCropPlacement.computeMaximizedLocalFrame(visibleFrame: visibleFrame)
                            if maxFrame != existing.window.frame {
                                existing.window.setFrame(maxFrame, display: true)
                            }
                        } else if prevState == .maximized {
                            let targetFrame: NSRect
                            if let saved = existing.preMaximizeFrame {
                                targetFrame = saved
                            } else {
                                let cur = existing.window.frame
                                let w = max(120, CGFloat(desc.bounds.width) * existing.projectionScale)
                                let h = max(80, CGFloat(desc.bounds.height) * existing.projectionScale) + Self.chromeHeight
                                targetFrame = NSRect(x: cur.minX, y: cur.maxY - h, width: w, height: h)
                            }
                            existing.preMaximizeFrame = nil
                            if targetFrame != existing.window.frame {
                                existing.window.setFrame(targetFrame, display: true)
                            }
                        }
                    } else if prevBounds.width != desc.bounds.width || prevBounds.height != desc.bounds.height {
                        let oldFrame = existing.window.frame
                        let newW = max(120, CGFloat(desc.bounds.width) * existing.projectionScale)
                        let newH = max(80, CGFloat(desc.bounds.height) * existing.projectionScale) + Self.chromeHeight
                        let nextFrame = NSRect(x: oldFrame.minX, y: oldFrame.maxY - newH, width: newW, height: newH)
                        if nextFrame != existing.window.frame {
                            existing.window.setFrame(nextFrame, display: true)
                        }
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
                if NSApp?.isActive == true {
                    focusedEntry.window.makeKeyAndOrderFront(nil)
                    focusedEntry.window.makeFirstResponder(focusedEntry.cropView)
                } else {
                    focusedEntry.window.orderFront(nil)
                }
            }
        }
        lastFocusedWindowId = nextFocusedId

        updateFloatingDock(with: state)
        hideMainWindowIfNeeded()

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

    private func triggerExitCoherence() {
        let exitCb = onExitCoherence
        exitCb?()
        teardownAll()
    }

    // MARK: - Main Window Hide / Restore

    private func hideMainWindowIfNeeded() {
        guard hiddenMainWindow == nil else { return }
        guard let app = NSApp,
              let mainWin = app.windows.first(where: { $0 is RemotersMainWindow }) else {
            return
        }
        hiddenMainWindow = mainWin
        if mainWin.styleMask.contains(.fullScreen) {
            if let existingObs = fullscreenExitObserver {
                NotificationCenter.default.removeObserver(existingObs)
                fullscreenExitObserver = nil
            }
            fullscreenExitObserver = NotificationCenter.default.addObserver(
                forName: NSWindow.didExitFullScreenNotification,
                object: mainWin,
                queue: .main
            ) { [weak self, weak mainWin] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    if let obs = self.fullscreenExitObserver {
                        NotificationCenter.default.removeObserver(obs)
                        self.fullscreenExitObserver = nil
                    }
                    if self.isLiveCoherenceActive, let mainWin, self.hiddenMainWindow === mainWin {
                        mainWin.orderOut(nil)
                    }
                }
            }
            mainWin.toggleFullScreen(nil)
        } else {
            mainWin.orderOut(nil)
        }
    }

    private func restoreMainWindowIfHidden() {
        if let obs = fullscreenExitObserver {
            NotificationCenter.default.removeObserver(obs)
            fullscreenExitObserver = nil
        }
        guard let mainWin = hiddenMainWindow else { return }
        hiddenMainWindow = nil
        mainWin.makeKeyAndOrderFront(nil)
        NSApp?.activate(ignoringOtherApps: true)
    }

    // MARK: - Direct Store Observation (Immune to Off-Screen SwiftUI Throttling)

    private func ensureStoreObservationActive() {
        guard !isObservingStore, observedStore != nil, sessionId != 0 else { return }
        isObservingStore = true
        armStoreObservation()
    }

    private func armStoreObservation() {
        guard isObservingStore, isLiveCoherenceActive, let store = observedStore, sessionId != 0 else {
            isObservingStore = false
            return
        }
        let sid = sessionId
        withObservationTracking {
            _ = store.activeTab
            _ = store.locale
            _ = store.themePreference
            _ = store.swapCmdCtrlForNonMac
            if let tab = store.sessions.first(where: { $0.id == sid }) {
                _ = tab.coherence
                _ = tab.status
                _ = tab.canControl
                _ = tab.controlling
            }
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                self?.handleObservedStoreChange()
            }
        }
    }

    private func handleObservedStoreChange() {
        guard isObservingStore, isLiveCoherenceActive, let store = observedStore else {
            isObservingStore = false
            return
        }
        let sid = sessionId
        guard case .session(let activeSid) = store.activeTab,
              activeSid == sid,
              let tab = store.sessions.first(where: { $0.id == sid }),
              tab.status == .live,
              let coherence = tab.coherence,
              !coherence.isFixtureStage else {
            if let idx = store.sessions.firstIndex(where: { $0.id == sid }),
               store.sessions[idx].status != .live,
               store.sessions[idx].coherence != nil {
                store.sessions[idx].coherence = nil
            }
            teardownAll()
            return
        }

        canControl = tab.canControl && tab.controlling
        swapCmdCtrl = store.swapCmdCtrlForNonMac
        dockModel.strings = store.strings
        dockModel.themePreference = store.themePreference
        dockModel.canControl = canControl
        syncSnapshot(coherence)
        armStoreObservation()
    }

    // MARK: - Floating Coherence Dock & Apps Popover

    private func updateFloatingDock(with state: CoherenceState) {
        guard NSApp != nil else { return }

        // Keep top-level pills sorted stably by windowId so taskbar items don't jump on focus.
        let topLevel = state.windows
            .filter { !$0.isPopup }
            .sorted { $0.windowId < $1.windowId }
        dockModel.windows = topLevel
        dockModel.apps = state.apps
        dockModel.canControl = canControl
        if let store = observedStore {
            dockModel.strings = store.strings
            dockModel.themePreference = store.themePreference
        }

        if dockPanel == nil {
            createDockPanel()
        }
        guard let dockPanel, let hosting = dockHostingView, let vfx = dockVisualEffect else { return }
        dockPanel.appearance = dockModel.themePreference.nsAppearance
        hosting.layoutSubtreeIfNeeded()
        let fit = hosting.fittingSize
        let width = max(240, min((NSScreen.main?.visibleFrame.width ?? 1440) - 32, ceil(fit.width)))
        let height = max(42, ceil(fit.height))

        let visibleFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let targetFrame: NSRect
        if dockWasManuallyMoved {
            let oldCenterX = dockPanel.frame.midX
            let clampedX = min(
                max(visibleFrame.minX + 12, oldCenterX - width * 0.5),
                max(visibleFrame.minX + 12, visibleFrame.maxX - width - 12)
            )
            let clampedY = min(
                max(visibleFrame.minY + 10, dockPanel.frame.minY),
                max(visibleFrame.minY + 10, visibleFrame.maxY - height - 10)
            )
            targetFrame = NSRect(x: clampedX, y: clampedY, width: width, height: height)
        } else {
            let x = visibleFrame.midX - width * 0.5
            let y = visibleFrame.minY + 14
            targetFrame = NSRect(x: x, y: y, width: width, height: height)
        }

        dockPanel.setFrame(targetFrame, display: true)
        vfx.frame = NSRect(origin: .zero, size: targetFrame.size)
        vfx.layer?.cornerRadius = height * 0.5
        hosting.frame = NSRect(origin: .zero, size: targetFrame.size)
        if !dockPanel.isVisible {
            dockPanel.orderFrontRegardless()
        }

        if dockModel.appsOpen {
            repositionAppsPopoverPanel()
        }
    }

    private func createDockPanel() {
        let initialRect = NSRect(x: 0, y: 0, width: 320, height: 42)
        let panel = CoherenceDockPanel(contentRect: initialRect)
        panel.delegate = self

        let vfx = NSVisualEffectView(frame: NSRect(origin: .zero, size: initialRect.size))
        vfx.material = .popover
        vfx.blendingMode = .behindWindow
        vfx.state = .active
        vfx.wantsLayer = true
        vfx.layer?.cornerRadius = initialRect.height * 0.5
        vfx.layer?.masksToBounds = true
        vfx.autoresizingMask = [.width, .height]

        let root = CoherenceDockBarView(
            model: dockModel,
            onToggleApps: { [weak self] in
                self?.toggleAppsPopover()
            },
            onSelectWindow: { [weak self] win in
                self?.handleDockSelectWindow(win)
            },
            onExitCoherence: { [weak self] in
                self?.triggerExitCoherence()
            }
        )
        let hosting = NSHostingView(rootView: root)
        hosting.frame = vfx.bounds
        hosting.autoresizingMask = [.width, .height]
        vfx.addSubview(hosting)

        panel.contentView = vfx
        dockPanel = panel
        dockVisualEffect = vfx
        dockHostingView = hosting
        dockWasManuallyMoved = false
    }

    private func toggleAppsPopover() {
        if dockModel.appsOpen {
            closeAppsPopover()
        } else {
            openAppsPopover()
        }
    }

    private func openAppsPopover() {
        dockModel.appsOpen = true
        if dockModel.apps.isEmpty {
            bridge?.listCoherenceApps(sessionId: sessionId)
        }
        if appsPopoverPanel == nil {
            let initialRect = NSRect(x: 0, y: 0, width: 380, height: 180)
            let panel = CoherenceDockPanel(contentRect: initialRect)
            panel.isMovableByWindowBackground = false

            let vfx = NSVisualEffectView(frame: NSRect(origin: .zero, size: initialRect.size))
            vfx.material = .popover
            vfx.blendingMode = .behindWindow
            vfx.state = .active
            vfx.wantsLayer = true
            vfx.layer?.cornerRadius = 12
            vfx.layer?.masksToBounds = true
            vfx.autoresizingMask = [.width, .height]

            let root = CoherenceAppsPopoverView(
                model: dockModel,
                onLaunchApp: { [weak self] app in
                    guard let self else { return }
                    self.bridge?.sendCoherenceCommand(
                        sessionId: self.sessionId,
                        command: ["type": "launch_app", "app_id": app.id]
                    )
                    self.closeAppsPopover()
                },
                onClose: { [weak self] in
                    self?.closeAppsPopover()
                }
            )
            let hosting = NSHostingView(rootView: root)
            hosting.frame = vfx.bounds
            hosting.autoresizingMask = [.width, .height]
            vfx.addSubview(hosting)

            panel.contentView = vfx
            appsPopoverPanel = panel
            appsHostingView = hosting
        }
        repositionAppsPopoverPanel()
        appsPopoverPanel?.orderFrontRegardless()
    }

    private func repositionAppsPopoverPanel() {
        guard let panel = appsPopoverPanel,
              let hosting = appsHostingView,
              let dockFrame = dockPanel?.frame else {
            return
        }
        panel.appearance = dockModel.themePreference.nsAppearance
        hosting.layoutSubtreeIfNeeded()
        let fit = hosting.fittingSize
        let width: CGFloat = 380
        let height = max(90, min(300, ceil(fit.height)))
        let visibleFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let x = min(
            max(visibleFrame.minX + 12, dockFrame.midX - width * 0.5),
            max(visibleFrame.minX + 12, visibleFrame.maxX - width - 12)
        )
        let preferredY = dockFrame.maxY + 10
        let y: CGFloat
        if preferredY + height <= visibleFrame.maxY - 8 {
            y = preferredY
        } else {
            y = max(visibleFrame.minY + 12, dockFrame.minY - height - 10)
        }
        panel.setFrame(NSRect(x: x, y: y, width: width, height: height), display: true)
    }

    private func closeAppsPopover() {
        dockModel.appsOpen = false
        appsPopoverPanel?.orderOut(nil)
    }

    private func teardownDock() {
        closeAppsPopover()
        appsPopoverPanel?.delegate = nil
        appsPopoverPanel = nil
        appsHostingView = nil

        dockPanel?.delegate = nil
        dockPanel?.orderOut(nil)
        dockPanel = nil
        dockHostingView = nil
        dockVisualEffect = nil
        dockWasManuallyMoved = false
        dockModel.windows = []
        dockModel.apps = []
    }

    private func handleDockSelectWindow(_ win: CoherenceWindowDescriptor) {
        closeAppsPopover()
        if win.state == .minimized {
            bridge?.sendCoherenceCommand(
                sessionId: sessionId,
                command: ["type": "set_window_state", "window_id": win.windowId, "state": "normal"]
            )
        }
        bridge?.sendCoherenceCommand(
            sessionId: sessionId,
            command: ["type": "focus_window", "window_id": win.windowId]
        )
        bringWindowToFront(win.windowId)
    }

    // MARK: - Window Frame & Projection Helpers

    private func projectedFrame(
        for desc: CoherenceWindowDescriptor,
        scale: CGFloat,
        visibleFrame: CGRect
    ) -> NSRect {
        // Popups stay anchored relative to their moved local owner window.
        if desc.isPopup,
           let ownerEntry = ownerEntry(for: desc),
           !ownerEntry.isHiddenMinimized {
            let w = max(40, min(visibleFrame.width * 0.9, CGFloat(desc.bounds.width) * scale))
            let h = max(30, min(visibleFrame.height * 0.9, CGFloat(desc.bounds.height) * scale))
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

        if desc.isPopup {
            let w = max(40, min(visibleFrame.width * 0.9, CGFloat(desc.bounds.width) * scale))
            let h = max(30, min(visibleFrame.height * 0.9, CGFloat(desc.bounds.height) * scale))
            let topOffset = max(0, CGFloat(desc.bounds.y)) * scale
            let leftOffset = max(0, CGFloat(desc.bounds.x)) * scale
            let x = min(max(visibleFrame.minX, visibleFrame.minX + leftOffset), max(visibleFrame.minX, visibleFrame.maxX - w))
            let y = max(visibleFrame.minY, visibleFrame.maxY - topOffset - h)
            return NSRect(x: x, y: y, width: w, height: h)
        }

        return CoherenceCropPlacement.computeTopLevelWindowFrame(
            bounds: desc.bounds,
            scale: scale,
            visibleFrame: visibleFrame,
            chromeHeight: Self.chromeHeight
        )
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
        isLiveCoherenceActive = false
        isObservingStore = false
        teardownDock()

        for entry in entries.values {
            entry.window.delegate = nil
            entry.window.orderOut(nil)
        }
        entries.removeAll()
        lastFocusedWindowId = nil
        atlasWidth = nil
        atlasHeight = nil
        cropLock.lock()
        activeRenderers = []
        cachedFrame = nil
        cropLock.unlock()

        restoreMainWindowIfHidden()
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
        if !desc.isPopup {
            win.minSize = NSSize(width: 260, height: 180)
        }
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
            screenHeight: screenHeight,
            atlasWidth: atlasWidth,
            atlasHeight: atlasHeight
        )
        cropView.bridge = bridge
        cropView.sessionId = sessionId
        cropView.hostOs = hostOs
        cropView.canControl = canControl
        cropView.swapCmdCtrl = swapCmdCtrl
        cropView.remoteCursor = remoteCursor
        let wid = desc.windowId
        cropView.onRequestRemoteFocus = { [weak self] in
            self?.requestRemoteFocus(wid)
        }
        cropView.onLiveResizeFrame = { [weak self] frame, isFinal in
            self?.handleLocalResize(windowId: wid, frame: frame, isFinal: isFinal)
        }
        cropView.onExitCoherence = { [weak self] in
            self?.triggerExitCoherence()
        }
        cropView.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(cropView)

        NSLayoutConstraint.activate([
            cropView.topAnchor.constraint(equalTo: container.topAnchor),
            cropView.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            cropView.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            cropView.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])

        var dragPill: CoherenceHoverDragPillView?
        if !desc.isPopup {
            let pill = CoherenceHoverDragPillView(frame: .zero)
            pill.translatesAutoresizingMaskIntoConstraints = false
            pill.setFocused(desc.isFocused)
            let wid = desc.windowId
            pill.onFocus = { [weak self] in
                guard let self else { return }
                self.requestRemoteFocus(wid)
                win.makeKeyAndOrderFront(nil)
                win.makeFirstResponder(cropView)
            }
            pill.onToggleMaximize = { [weak self] in
                guard let self, self.canControl, let entry = self.entries[wid] else { return }
                let nextState = entry.descriptor.state == .maximized ? "normal" : "maximized"
                self.bridge?.sendCoherenceCommand(
                    sessionId: self.sessionId,
                    command: ["type": "set_window_state", "window_id": wid, "state": nextState]
                )
            }
            container.addSubview(pill)
            NSLayoutConstraint.activate([
                pill.topAnchor.constraint(equalTo: container.topAnchor),
                pill.centerXAnchor.constraint(equalTo: container.centerXAnchor),
                pill.widthAnchor.constraint(equalToConstant: 140),
                pill.heightAnchor.constraint(equalToConstant: 14),
            ])
            dragPill = pill
        }

        win.contentView = container
        container.layoutSubtreeIfNeeded()
        cropView.updateCropFrame()
        if desc.isFocused && NSApp?.isActive == true {
            win.makeKeyAndOrderFront(nil)
            win.makeFirstResponder(cropView)
        } else {
            win.orderFront(nil)
        }
        return ProjectedEntry(
            window: win,
            dragPill: dragPill,
            cropView: cropView,
            descriptor: desc,
            projectionScale: scale,
            lastResizeSyncAt: .distantPast,
            suppressHostBoundsUntil: .distantPast,
            isHiddenMinimized: false,
            isLocallyResizing: false,
            preMaximizeFrame: nil
        )
    }

    private func handleLocalResize(windowId wid: UInt64, frame: NSRect, isFinal: Bool) {
        guard var entry = entries[wid], !entry.descriptor.isPopup else { return }
        let now = Date()
        entry.isLocallyResizing = !isFinal
        entry.suppressHostBoundsUntil = now.addingTimeInterval(isFinal ? 0.60 : Self.hostBoundsSuppressWindow)
        if !isFinal && now.timeIntervalSince(entry.lastResizeSyncAt) < Self.resizeThrottleInterval {
            entries[wid] = entry
            return
        }
        entry.lastResizeSyncAt = now
        entries[wid] = entry

        guard canControl else { return }
        let resized = CoherenceCropPlacement.computeResizedHostBounds(
            localFrameSize: frame.size,
            scale: entry.projectionScale,
            originX: entry.descriptor.bounds.x,
            originY: entry.descriptor.bounds.y,
            chromeHeight: Self.chromeHeight,
            screenWidth: screenWidth,
            screenHeight: screenHeight
        )
        bridge?.sendCoherenceCommand(
            sessionId: sessionId,
            command: [
                "type": "move_resize_window",
                "window_id": wid,
                "bounds": [
                    "x": resized.x,
                    "y": resized.y,
                    "width": resized.width,
                    "height": resized.height,
                ],
            ]
        )
    }

    // MARK: - NSWindowDelegate

    public func windowDidBecomeKey(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let match = entries.first(where: { $0.value.window === win }) else {
            return
        }
        requestRemoteFocus(match.key)
        win.makeFirstResponder(match.value.cropView)
    }

    public func windowDidMove(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow else {
            return
        }
        if win === dockPanel {
            dockWasManuallyMoved = true
            if dockModel.appsOpen {
                repositionAppsPopoverPanel()
            }
            return
        }
        if let wid = entries.first(where: { $0.value.window === win })?.key,
           var entry = entries[wid],
           !entry.descriptor.isPopup {
            entry.suppressHostBoundsUntil = Date().addingTimeInterval(Self.hostBoundsSuppressWindow)
            entries[wid] = entry
        }
    }

    public func windowWillStartLiveResize(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let wid = entries.first(where: { $0.value.window === win })?.key else {
            return
        }
        handleLocalResize(windowId: wid, frame: win.frame, isFinal: false)
    }

    public func windowDidResize(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let wid = entries.first(where: { $0.value.window === win })?.key else {
            return
        }
        handleLocalResize(windowId: wid, frame: win.frame, isFinal: false)
    }

    public func windowDidEndLiveResize(_ notification: Notification) {
        guard !isSyncingFromHost,
              let win = notification.object as? NSWindow,
              let wid = entries.first(where: { $0.value.window === win })?.key else {
            return
        }
        handleLocalResize(windowId: wid, frame: win.frame, isFinal: true)
    }
}
