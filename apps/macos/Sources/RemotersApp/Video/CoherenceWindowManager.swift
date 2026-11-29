import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import QuartzCore

/// Pure crop placement math for projecting a remote window rect `(windowRect)` from a shared
/// `screenWidth x screenHeight` remote desktop frame into a local `canvasWidth x canvasHeight` view.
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

/// Hardware-cropped `AVSampleBufferDisplayLayer` host for a single projected Coherence window.
/// Shares the exact same `CVPixelBuffer` as the primary session without duplicate decoding,
/// and updates inside `CATransaction.setDisableActions(true)` during live drag/resize.
private final class CoherenceCropSurfaceView: NSView {
    private let clipLayer = CALayer()
    private let displayLayer = AVSampleBufferDisplayLayer()
    let rendererBox: CropVideoRendererBox

    var descriptor: CoherenceWindowDescriptor
    var screenWidth: Int
    var screenHeight: Int

    init(descriptor: CoherenceWindowDescriptor, screenWidth: Int, screenHeight: Int) {
        self.descriptor = descriptor
        self.screenWidth = screenWidth
        self.screenHeight = screenHeight
        self.rendererBox = CropVideoRendererBox(renderer: displayLayer.sampleBufferRenderer)
        super.init(frame: .zero)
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
        clipLayer.frame = bounds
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
}

/// Custom draggable Coherence titlebar strip using native `NSWindow.performWindowDrag(with:)`
/// so dragging a projected remote window moves smoothly in native WindowServer coordinates
/// without stalling `AVSampleBufferDisplayLayer` (which runs on `.commonModes`).
private final class CoherenceChromeBarView: NSView {
    private let titleLabel = NSTextField(labelWithString: "")
    private let closeButton = NSButton(title: "✕", target: nil, action: nil)
    var onClose: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.92).cgColor

        titleLabel.font = .systemFont(ofSize: 11.5, weight: .semibold)
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.translatesAutoresizingMaskIntoConstraints = false

        closeButton.isBordered = false
        closeButton.font = .systemFont(ofSize: 11, weight: .medium)
        closeButton.target = self
        closeButton.action = #selector(handleClose)
        closeButton.translatesAutoresizingMaskIntoConstraints = false

        addSubview(titleLabel)
        addSubview(closeButton)
        NSLayoutConstraint.activate([
            titleLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            titleLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: closeButton.leadingAnchor, constant: -8),
            closeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            closeButton.centerYAnchor.constraint(equalTo: centerYAnchor),
            closeButton.widthAnchor.constraint(equalToConstant: 22),
        ])
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) not supported") }

    func setTitle(_ title: String) {
        titleLabel.stringValue = title
    }

    override func mouseDown(with event: NSEvent) {
        // Native macOS WindowServer drag — smooth 120Hz while video keeps presenting on .commonModes.
        window?.performDrag(with: event)
    }

    @objc private func handleClose() {
        onClose?()
    }
}

/// Manages native borderless `NSWindow` instances projecting live remote Coherence windows.
/// Zero windows and zero resources are allocated when Coherence Mode is off.
@MainActor
public final class CoherenceWindowManager: NSObject, NSWindowDelegate {
    private struct ProjectedEntry {
        let window: NSWindow
        let chromeBar: CoherenceChromeBarView?
        let cropView: CoherenceCropSurfaceView
        var descriptor: CoherenceWindowDescriptor
        var lastResizeSyncAt: Date
    }

    public static let chromeHeight: CGFloat = 28
    private static let resizeThrottleInterval: TimeInterval = 0.033

    private weak var bridge: EngineBridge?
    private var sessionId: UInt64 = 0
    private var screenWidth: Int = 2560
    private var screenHeight: Int = 1440
    private var entries: [UInt64: ProjectedEntry] = [:]
    private let cropLock = NSLock()
    private nonisolated(unsafe) var activeRenderers: [CropVideoRendererBox] = []

    public func configure(bridge: EngineBridge, sessionId: UInt64) {
        self.bridge = bridge
        self.sessionId = sessionId
    }

    public func syncSnapshot(_ state: CoherenceState?) {
        guard let state, !state.isFixtureStage else {
            teardownAll()
            return
        }
        screenWidth = max(1, state.screenWidth)
        screenHeight = max(1, state.screenHeight)

        let activeIds = Set(state.windows.map(\.windowId))
        for staleId in entries.keys where !activeIds.contains(staleId) {
            entries[staleId]?.window.orderOut(nil)
            entries.removeValue(forKey: staleId)
        }

        for desc in state.windows.prefix(32) {
            if desc.state == .minimized {
                entries[desc.windowId]?.window.orderOut(nil)
                continue
            }
            if var existing = entries[desc.windowId] {
                existing.descriptor = desc
                existing.cropView.descriptor = desc
                existing.cropView.screenWidth = screenWidth
                existing.cropView.screenHeight = screenHeight
                existing.chromeBar?.setTitle(desc.title.isEmpty ? desc.appName : desc.title)
                existing.cropView.updateCropFrame()
                entries[desc.windowId] = existing
            } else {
                entries[desc.windowId] = createProjectedWindow(for: desc)
            }
        }
        refreshActiveCropViewSnapshot()
    }

    private func refreshActiveCropViewSnapshot() {
        let renderers = entries.values.map(\.cropView.rendererBox)
        cropLock.lock()
        activeRenderers = renderers
        cropLock.unlock()
    }

    /// Thread-safe zero-copy fan-out invoked directly from `OffMainVideoPresenter`'s `.userInteractive`
    /// serial queue so dragging any projected `NSWindow` NEVER drops frames.
    public nonisolated func broadcastFrame(_ pixelBuffer: CVPixelBuffer, isHdr: Bool) {
        cropLock.lock()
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
        refreshActiveCropViewSnapshot()
    }

    private func createProjectedWindow(for desc: CoherenceWindowDescriptor) -> ProjectedEntry {
        let chromeH: CGFloat = desc.isPopup ? 0 : Self.chromeHeight
        let screenFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let w = max(120, min(screenFrame.width * 0.85, CGFloat(desc.bounds.width) * 0.6))
        let h = max(80, min(screenFrame.height * 0.85, CGFloat(desc.bounds.height) * 0.6)) + chromeH
        let rect = NSRect(
            x: screenFrame.minX + 80 + CGFloat((desc.windowId % 5) * 28),
            y: screenFrame.maxY - h - 80 - CGFloat((desc.windowId % 4) * 24),
            width: w,
            height: h
        )

        let styleMask: NSWindow.StyleMask = desc.isPopup ? [.borderless] : [.borderless, .resizable]
        let win = NSWindow(contentRect: rect, styleMask: styleMask, backing: .buffered, defer: false)
        win.isOpaque = false
        win.backgroundColor = .clear
        win.hasShadow = true
        win.level = desc.isPopup ? .floating : .normal
        win.delegate = self

        let container = NSView(frame: NSRect(origin: .zero, size: rect.size))
        container.wantsLayer = true
        container.layer?.cornerRadius = desc.isPopup ? 8 : 10
        container.layer?.masksToBounds = true

        let cropView = CoherenceCropSurfaceView(
            descriptor: desc,
            screenWidth: screenWidth,
            screenHeight: screenHeight
        )
        cropView.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(cropView)

        var chromeBar: CoherenceChromeBarView?
        if !desc.isPopup {
            let bar = CoherenceChromeBarView(frame: .zero)
            bar.translatesAutoresizingMaskIntoConstraints = false
            bar.setTitle(desc.title.isEmpty ? desc.appName : desc.title)
            let wid = desc.windowId
            bar.onClose = { [weak self] in
                guard let self else { return }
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
        win.makeKeyAndOrderFront(nil)
        return ProjectedEntry(
            window: win,
            chromeBar: chromeBar,
            cropView: cropView,
            descriptor: desc,
            lastResizeSyncAt: .distantPast
        )
    }

    public func windowDidResize(_ notification: Notification) {
        guard let win = notification.object as? NSWindow,
              let wid = entries.first(where: { $0.value.window === win })?.key,
              var entry = entries[wid],
              !entry.descriptor.isPopup else {
            return
        }
        let now = Date()
        guard now.timeIntervalSince(entry.lastResizeSyncAt) >= Self.resizeThrottleInterval else { return }
        entry.lastResizeSyncAt = now
        entries[wid] = entry

        // Preserve host (x, y) while syncing resized (width, height) back to the remote host.
        let contentH = max(80, Int(win.frame.height - Self.chromeHeight))
        let contentW = max(120, Int(win.frame.width))
        bridge?.sendCoherenceCommand(
            sessionId: sessionId,
            command: [
                "type": "move_resize_window",
                "window_id": wid,
                "bounds": [
                    "x": entry.descriptor.bounds.x,
                    "y": entry.descriptor.bounds.y,
                    "width": contentW,
                    "height": contentH,
                ],
            ]
        )
    }
}
