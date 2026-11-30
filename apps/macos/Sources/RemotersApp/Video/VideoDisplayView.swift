import AppKit
import AVFoundation
import CoreMedia
import CoreVideo
import CRemotersDesktop
import QuartzCore
import SwiftUI

/// Cache key for reusing `CMVideoFormatDescription` across identical steady-state frames
/// (avoids per-frame CoreMedia format description churn at 120Hz/144Hz/360Hz).
public struct FormatDescCacheKey: Equatable, Sendable {
    public let width: Int
    public let height: Int
    public let pixelFormat: OSType
    public let isHdr: Bool
}

/// Pure math & CoreMedia/CoreVideo color-accuracy helpers matching
/// `crates/desktop/src/platform/macos_video_layer.rs`.
public enum VideoColorAndGeometry {
    /// Returns `true` for 8-bit SDR NV12 pixel formats (`420f` and `420v`), excluding 10-bit HDR P010 (`x420`).
    public static func isSdr8BitPixelFormat(_ pixelFormat: OSType) -> Bool {
        pixelFormat == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
            || pixelFormat == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }

    /// Computes centered aspect-fit rect inside `viewport` for a `frameWidth x frameHeight` stream.
    public static func aspectFitRect(in viewport: CGRect, frameWidth: Int, frameHeight: Int) -> CGRect {
        guard viewport.width > 0, viewport.height > 0, frameWidth > 0, frameHeight > 0 else {
            return viewport
        }
        let fw = CGFloat(frameWidth)
        let fh = CGFloat(frameHeight)
        let scale = min(viewport.width / fw, viewport.height / fh)
        let fittedW = fw * scale
        let fittedH = fh * scale
        return CGRect(
            x: viewport.origin.x + (viewport.width - fittedW) * 0.5,
            y: viewport.origin.y + (viewport.height - fittedH) * 0.5,
            width: fittedW,
            height: fittedH
        )
    }

    /// Tags 8-bit SDR frames with ITU-R BT.709 primaries + sRGB transfer (`1-13-1`) so
    /// `AVSampleBufferDisplayLayer` matches macOS Extended sRGB on Mini-LED XDR displays
    /// without shifting to BT.1886 2.4 gamma. Leaves 10-bit PQ HDR10 (`ST.2084` / `BT.2020`)
    /// buffers untouched for native XDR HDR headroom presentation.
    public static func normalizeColorAttachments(on pixelBuffer: CVPixelBuffer, isHdr: Bool) {
        guard !isHdr else { return }
        let pixelFormat = CVPixelBufferGetPixelFormatType(pixelBuffer)
        guard isSdr8BitPixelFormat(pixelFormat) else { return }
        CVBufferSetAttachment(
            pixelBuffer,
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2,
            .shouldPropagate
        )
        CVBufferSetAttachment(
            pixelBuffer,
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_sRGB,
            .shouldPropagate
        )
        CVBufferSetAttachment(
            pixelBuffer,
            kCVImageBufferYCbCrMatrixKey,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            .shouldPropagate
        )
    }

    /// Wraps a `CVPixelBuffer` into a display-immediately `CMSampleBuffer` for minimal latency,
    /// reusing `cachedFormatDesc` when `(width, height, pixelFormat, isHdr)` is unchanged.
    public static func makeImmediateSampleBuffer(
        pixelBuffer: CVPixelBuffer,
        sampleSeq: Int64,
        isHdr: Bool = false,
        cachedKey: inout FormatDescCacheKey?,
        cachedFormatDesc: inout CMVideoFormatDescription?
    ) -> CMSampleBuffer? {
        let key = FormatDescCacheKey(
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer),
            pixelFormat: CVPixelBufferGetPixelFormatType(pixelBuffer),
            isHdr: isHdr
        )
        let formatDesc: CMVideoFormatDescription
        if cachedKey == key, let existing = cachedFormatDesc {
            formatDesc = existing
        } else {
            var created: CMVideoFormatDescription?
            let fmtStatus = CMVideoFormatDescriptionCreateForImageBuffer(
                allocator: kCFAllocatorDefault,
                imageBuffer: pixelBuffer,
                formatDescriptionOut: &created
            )
            guard fmtStatus == noErr, let valid = created else { return nil }
            cachedKey = key
            cachedFormatDesc = valid
            formatDesc = valid
        }

        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: max(1, sampleSeq), timescale: 600),
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        let sampleStatus = CMSampleBufferCreateReadyWithImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescription: formatDesc,
            sampleTiming: &timing,
            sampleBufferOut: &sampleBuffer
        )
        guard sampleStatus == noErr, let sampleBuffer else { return nil }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            let attachKey = Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque()
            let val = Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            CFDictionarySetValue(dict, attachKey, val)
        }
        return sampleBuffer
    }
}

/// Tracks independent live and rewind frame sequences so toggling between Live and Instant Rewind
/// never collides on equal sequence numbers and always presents the first frame immediately.
public struct FrameSequenceTracker: Equatable, Sendable {
    public private(set) var lastLiveSeq: UInt64 = 0
    public private(set) var lastRewindSeq: UInt64 = 0
    public private(set) var rewindMode: Bool = false

    public init() {}

    public var currentLastSeq: UInt64 {
        rewindMode ? lastRewindSeq : lastLiveSeq
    }

    public mutating func setRewindMode(_ next: Bool) {
        guard rewindMode != next else { return }
        rewindMode = next
        if next {
            lastRewindSeq = 0
        } else {
            lastLiveSeq = 0
        }
    }

    public mutating func recordPresented(seq: UInt64, isRewind: Bool) {
        if isRewind {
            lastRewindSeq = seq
        } else {
            lastLiveSeq = seq
        }
    }

    public mutating func resetAll() {
        lastLiveSeq = 0
        lastRewindSeq = 0
    }
}

/// Off-main-thread dedicated serial video presenter (zero-drop 120Hz/144Hz/360Hz invariant).
///
/// Driven directly by `RemotersEngineConfig.video_wake_callback` on a `.userInteractive`
/// serial GCD queue — completely decoupled from `MainActor`, SwiftUI `body` diffing,
/// `CVDisplayLink`, and `NSEventTrackingRunLoopMode` during `NSWindow` drag/resize.
private final class OffMainVideoPresenter: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.remoters.macos.video-present", qos: .userInteractive)
    private let stateLock = NSLock()
    private let renderer: AVSampleBufferVideoRenderer
    private weak var bridge: EngineBridge?
    private var sessionId: UInt64 = 0
    private var primaryLayerHidden: Bool = false
    private var videoWakeId: UUID?
    private var seqTracker = FrameSequenceTracker()
    private var lastOverlayGen: UInt64 = 0
    private var sampleSeq: Int64 = 1
    private var cachedKey: FormatDescCacheKey?
    private var cachedFormatDesc: CMVideoFormatDescription?
    private var drainScheduled = false

    var onFrameSizeChanged: (@Sendable (Int, Int) -> Void)?
    var onStaticOverlayChanged: (@Sendable (Bool, CGImage?) -> Void)?
    var onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)?

    init(renderer: AVSampleBufferVideoRenderer) {
        self.renderer = renderer
    }

    deinit {
        detach()
    }

    func attach(bridge: EngineBridge, sessionId: UInt64, rewindMode: Bool, primaryLayerHidden: Bool) {
        stateLock.lock()
        let same = (self.bridge === bridge && self.sessionId == sessionId)
        self.seqTracker.setRewindMode(rewindMode)
        self.primaryLayerHidden = primaryLayerHidden
        stateLock.unlock()

        if same {
            triggerDrain()
            return
        }
        detach()

        stateLock.lock()
        self.bridge = bridge
        self.sessionId = sessionId
        self.seqTracker.resetAll()
        self.seqTracker.setRewindMode(rewindMode)
        self.primaryLayerHidden = primaryLayerHidden
        self.lastOverlayGen = 0
        stateLock.unlock()

        queue.async { [weak self] in
            guard let self else { return }
            self.cachedKey = nil
            self.cachedFormatDesc = nil
            self.renderer.flush(removingDisplayedImage: true, completionHandler: nil)
        }

        let wakeId = bridge.addVideoWakeHandler { [weak self] wokenSid, _ in
            guard let self else { return }
            self.stateLock.lock()
            let matches = (self.sessionId == wokenSid)
            self.stateLock.unlock()
            if matches {
                self.triggerDrain()
            }
        }
        stateLock.lock()
        self.videoWakeId = wakeId
        stateLock.unlock()
        triggerDrain()
    }

    func detach() {
        stateLock.lock()
        let b = bridge
        let wid = videoWakeId
        bridge = nil
        videoWakeId = nil
        sessionId = 0
        stateLock.unlock()
        if let b, let wid {
            b.removeVideoWakeHandler(wid)
        }
    }

    func triggerDrain() {
        stateLock.lock()
        if drainScheduled {
            stateLock.unlock()
            return
        }
        drainScheduled = true
        stateLock.unlock()

        queue.async { [weak self] in
            self?.drainOnVideoQueue()
        }
    }

    private func drainOnVideoQueue() {
        stateLock.lock()
        drainScheduled = false
        let b = bridge
        let sid = sessionId
        let isRewind = seqTracker.rewindMode
        let lastSeq = seqTracker.currentLastSeq
        let hidePrimary = primaryLayerHidden
        let lastGen = lastOverlayGen
        stateLock.unlock()

        guard let b, sid != 0 else { return }

        let ownedFrame = isRewind
            ? b.acquireRewindFrame(sessionId: sid, lastSeenSeq: lastSeq)
            : b.acquireVideoFrame(sessionId: sid, lastSeenSeq: lastSeq)

        if let frame = ownedFrame {
            stateLock.lock()
            seqTracker.recordPresented(seq: frame.frameSeq, isRewind: isRewind)
            stateLock.unlock()

            if frame.width > 0 && frame.height > 0 {
                onFrameSizeChanged?(frame.width, frame.height)
            }
            if let pixelBuffer = frame.pixelBuffer {
                if !hidePrimary {
                    enqueueOnVideoQueue(pixelBuffer: pixelBuffer, isHdr: frame.isHdr)
                }
                onPresentedPixelBuffer?(pixelBuffer, frame.width, frame.height, frame.isHdr)
            }
        }

        if hidePrimary {
            return
        }

        let overlayRes = b.acquireStaticOverlay(sessionId: sid, lastSeenGeneration: lastGen)
        if !overlayRes.active {
            onStaticOverlayChanged?(false, nil)
        } else if let overlay = overlayRes.overlay {
            stateLock.lock()
            lastOverlayGen = overlay.generation
            stateLock.unlock()
            onStaticOverlayChanged?(true, overlay.makeCGImage())
        }
    }

    func enqueueOnVideoQueue(pixelBuffer: CVPixelBuffer, isHdr: Bool) {
        if renderer.status == .failed || renderer.requiresFlushToResumeDecoding || !renderer.isReadyForMoreMediaData {
            renderer.flush()
        }
        VideoColorAndGeometry.normalizeColorAttachments(on: pixelBuffer, isHdr: isHdr)
        guard let sample = VideoColorAndGeometry.makeImmediateSampleBuffer(
            pixelBuffer: pixelBuffer,
            sampleSeq: sampleSeq,
            isHdr: isHdr,
            cachedKey: &cachedKey,
            cachedFormatDesc: &cachedFormatDesc
        ) else {
            return
        }
        sampleSeq = sampleSeq == Int64.max ? 1 : sampleSeq + 1
        renderer.enqueue(sample)
        if renderer.status == .failed {
            renderer.flush(removingDisplayedImage: true, completionHandler: nil)
        }
    }

    func flush() {
        queue.async { [weak self] in
            self?.renderer.flush(removingDisplayedImage: true, completionHandler: nil)
        }
    }
}

/// Zero-drop 120Hz/144Hz/360Hz hardware video host `NSView` backed by `AVSampleBufferDisplayLayer`
/// plus an optional lossless Static-RGB `CALayer` overlay.
public final class VideoSurfaceNSView: NSView {
    private let containerLayer = CALayer()
    private let displayLayer = AVSampleBufferDisplayLayer()
    private let staticOverlayLayer = CALayer()
    private nonisolated(unsafe) var presenter: OffMainVideoPresenter?
    private var frameSize: CGSize = .zero
    private var attachedSessionId: UInt64 = 0

    public var onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)? {
        didSet { presenter?.onPresentedPixelBuffer = onPresentedPixelBuffer }
    }

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        self.presenter = OffMainVideoPresenter(renderer: displayLayer.sampleBufferRenderer)
        setupLayers()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        self.presenter = OffMainVideoPresenter(renderer: displayLayer.sampleBufferRenderer)
        setupLayers()
    }

    deinit {
        presenter?.detach()
    }

    private func setupLayers() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)

        containerLayer.masksToBounds = true
        containerLayer.isOpaque = true
        containerLayer.backgroundColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)

        displayLayer.videoGravity = .resizeAspect
        displayLayer.masksToBounds = true
        displayLayer.isOpaque = true
        displayLayer.backgroundColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)

        staticOverlayLayer.masksToBounds = true
        staticOverlayLayer.isOpaque = false
        staticOverlayLayer.isHidden = true
        staticOverlayLayer.contentsGravity = .resize

        containerLayer.addSublayer(displayLayer)
        containerLayer.addSublayer(staticOverlayLayer)

        self.layer = containerLayer
        self.wantsLayer = true
        CATransaction.commit()

        let weakRef = WeakVideoSurfaceRef(self)
        presenter?.onFrameSizeChanged = { width, height in
            CFRunLoopPerformBlock(CFRunLoopGetMain(), CFRunLoopMode.commonModes.rawValue) {
                MainActor.assumeIsolated {
                    weakRef.value?.updateFrameSize(CGSize(width: width, height: height))
                }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
        presenter?.onStaticOverlayChanged = { active, image in
            CFRunLoopPerformBlock(CFRunLoopGetMain(), CFRunLoopMode.commonModes.rawValue) {
                MainActor.assumeIsolated {
                    weakRef.value?.applyStaticOverlay(active: active, image: image)
                }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
    }

    public func attach(bridge: EngineBridge, sessionId: UInt64, rewindMode: Bool, primaryLayerHidden: Bool = false) {
        if attachedSessionId != sessionId {
            attachedSessionId = sessionId
            frameSize = .zero
            applyStaticOverlay(active: false, image: nil)
        }
        isHidden = primaryLayerHidden
        presenter?.attach(
            bridge: bridge,
            sessionId: sessionId,
            rewindMode: rewindMode,
            primaryLayerHidden: primaryLayerHidden
        )
    }

    public func flushDisplayedImage() {
        presenter?.flush()
        applyStaticOverlay(active: false, image: nil)
    }

    private func updateFrameSize(_ next: CGSize) {
        guard frameSize != next else { return }
        frameSize = next
        updateLayerFramesWithoutAnimation()
    }

    private func applyStaticOverlay(active: Bool, image: CGImage?) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if !active {
            staticOverlayLayer.isHidden = true
            staticOverlayLayer.contents = nil
        } else if let image {
            staticOverlayLayer.contents = image
            staticOverlayLayer.isHidden = false
        }
        CATransaction.commit()
    }

    public override func layout() {
        super.layout()
        updateLayerFramesWithoutAnimation()
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        updateLayerFramesWithoutAnimation()
    }

    private func updateLayerFramesWithoutAnimation() {
        let scale = window?.backingScaleFactor ?? 2.0
        let localBounds = bounds
        let fitted = frameSize.width > 0 && frameSize.height > 0
            ? VideoColorAndGeometry.aspectFitRect(
                in: localBounds,
                frameWidth: Int(frameSize.width),
                frameHeight: Int(frameSize.height)
            )
            : localBounds

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        containerLayer.frame = localBounds
        containerLayer.contentsScale = scale
        displayLayer.frame = fitted
        displayLayer.contentsScale = scale
        staticOverlayLayer.frame = fitted
        staticOverlayLayer.contentsScale = scale
        CATransaction.commit()
    }

    public override func hitTest(_ point: NSPoint) -> NSView? { nil }
    public override var acceptsFirstResponder: Bool { false }
    public override var mouseDownCanMoveWindow: Bool { false }
}

private final class WeakVideoSurfaceRef: @unchecked Sendable {
    weak var value: VideoSurfaceNSView?
    init(_ value: VideoSurfaceNSView) { self.value = value }
}

public struct NativeVideoLayerRepresentable: NSViewRepresentable {
    public let bridge: EngineBridge
    public let sessionId: UInt64
    public let rewindMode: Bool
    public let primaryLayerHidden: Bool
    public let onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)?

    public init(
        bridge: EngineBridge,
        sessionId: UInt64,
        rewindMode: Bool,
        primaryLayerHidden: Bool = false,
        onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)? = nil
    ) {
        self.bridge = bridge
        self.sessionId = sessionId
        self.rewindMode = rewindMode
        self.primaryLayerHidden = primaryLayerHidden
        self.onPresentedPixelBuffer = onPresentedPixelBuffer
    }

    public func makeNSView(context: Context) -> VideoSurfaceNSView {
        let view = VideoSurfaceNSView(frame: .zero)
        view.onPresentedPixelBuffer = onPresentedPixelBuffer
        view.attach(
            bridge: bridge,
            sessionId: sessionId,
            rewindMode: rewindMode,
            primaryLayerHidden: primaryLayerHidden
        )
        return view
    }

    public func updateNSView(_ nsView: VideoSurfaceNSView, context: Context) {
        nsView.onPresentedPixelBuffer = onPresentedPixelBuffer
        nsView.attach(
            bridge: bridge,
            sessionId: sessionId,
            rewindMode: rewindMode,
            primaryLayerHidden: primaryLayerHidden
        )
    }
}
