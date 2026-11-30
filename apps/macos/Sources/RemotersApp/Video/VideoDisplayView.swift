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

/// Preallocated fixed-capacity rolling buffer (`120` samples) for zero-allocation hot-path stats.
private struct SampleRing120: Sendable {
    private static let capacity = 120
    private var storage: [Double] = [Double](repeating: 0, count: capacity)
    private var nextIndex: Int = 0
    private(set) var count: Int = 0

    mutating func push(_ value: Double) {
        storage[nextIndex] = value
        nextIndex = (nextIndex + 1) % Self.capacity
        if count < Self.capacity {
            count += 1
        }
    }

    mutating func clear() {
        nextIndex = 0
        count = 0
    }

    func summary() -> (mean: Double, p50: Double, p95: Double, p99: Double, max: Double) {
        guard count > 0 else { return (0, 0, 0, 0, 0) }
        var slice = Array(storage[0..<count])
        var sum = 0.0
        for v in slice {
            sum += v
        }
        slice.sort()
        let p50Idx = min(count - 1, max(0, ((count * 50) + 99) / 100 - 1))
        let p95Idx = min(count - 1, max(0, ((count * 95) + 99) / 100 - 1))
        let p99Idx = min(count - 1, max(0, ((count * 99) + 99) / 100 - 1))
        return (
            mean: sum / Double(count),
            p50: slice[p50Idx],
            p95: slice[p95Idx],
            p99: slice[p99Idx],
            max: slice[count - 1]
        )
    }
}

/// Zero-allocation per-frame cadence & ProMotion vsync micro-stutter probe.
///
/// Tracks:
/// - Consecutive `AVSampleBufferDisplayLayer.enqueue` intervals (`p50`/`p95`/`p99`/`max` ms, ignoring
///   static-desktop idle gaps > `idleGapThresholdMs`).
/// - Active-motion stutter buckets (`>14ms`, `>22ms`) & 4-bucket interval distribution.
/// - Mailbox frame sequence skips (`frameSeq > lastFrameSeq + 1`).
/// - Actual `CADisplayLink` ProMotion refresh cadence (`displayHz` vs `displayMaxHz`, `vsyncP95Ms`).
public struct PresenterCadenceProbe: Sendable {
    public static let idleGapThresholdMs: Double = 100.0

    private var frameIntervals = SampleRing120()
    private var enqueueCostsUs = SampleRing120()
    private var vsyncIntervals = SampleRing120()
    private var lastFrameTime: Double?
    private var lastVsyncTime: Double?
    private var lastFrameSeq: UInt64 = 0
    private var stutter14Ms: Int = 0
    private var stutter22Ms: Int = 0
    private var mailboxSkips: Int = 0
    private var bucketUnder10: Int = 0
    private var bucket10to14: Int = 0
    private var bucket14to22: Int = 0
    private var bucketOver22: Int = 0
    private var displayMaxHz: Int = 0
    private var sampleCount: Int = 0

    public init() {}

    public mutating func recordFrame(atSeconds now: Double, frameSeq: UInt64, enqueueDurationUs: Double) {
        if lastFrameSeq > 0 && frameSeq > lastFrameSeq + 1 {
            mailboxSkips += Int(frameSeq - lastFrameSeq - 1)
        }
        if frameSeq > lastFrameSeq {
            lastFrameSeq = frameSeq
        }

        enqueueCostsUs.push(max(0.0, enqueueDurationUs))

        if let prev = lastFrameTime {
            let dtMs = (now - prev) * 1000.0
            if dtMs > 0.0 && dtMs <= Self.idleGapThresholdMs {
                frameIntervals.push(dtMs)
                sampleCount += 1
                if dtMs < 10.0 {
                    bucketUnder10 += 1
                } else if dtMs <= 14.0 {
                    bucket10to14 += 1
                } else if dtMs <= 22.0 {
                    bucket14to22 += 1
                    stutter14Ms += 1
                } else {
                    bucketOver22 += 1
                    stutter14Ms += 1
                    stutter22Ms += 1
                }
            }
        }
        lastFrameTime = now
    }

    public mutating func recordVsync(atSeconds now: Double, maxHz: Int) {
        if maxHz > 0 {
            displayMaxHz = maxHz
        }
        if let prev = lastVsyncTime {
            let dtMs = (now - prev) * 1000.0
            if dtMs > 0.0 && dtMs <= Self.idleGapThresholdMs {
                vsyncIntervals.push(dtMs)
            }
        }
        lastVsyncTime = now
    }

    public mutating func reset() {
        frameIntervals.clear()
        enqueueCostsUs.clear()
        vsyncIntervals.clear()
        lastFrameTime = nil
        lastVsyncTime = nil
        lastFrameSeq = 0
        stutter14Ms = 0
        stutter22Ms = 0
        mailboxSkips = 0
        bucketUnder10 = 0
        bucket10to14 = 0
        bucket14to22 = 0
        bucketOver22 = 0
        sampleCount = 0
    }

    public func snapshot() -> PresentCadenceStats {
        let f = frameIntervals.summary()
        let e = enqueueCostsUs.summary()
        let v = vsyncIntervals.summary()
        let presentedFps = f.mean > 0.0 ? (1000.0 / f.mean) : 0.0
        let displayHz = v.mean > 0.0 ? (1000.0 / v.mean) : 0.0
        return PresentCadenceStats(
            presentedFps: presentedFps,
            p50Ms: f.p50,
            p95Ms: f.p95,
            p99Ms: f.p99,
            maxMs: f.max,
            bucketUnder10: bucketUnder10,
            bucket10to14: bucket10to14,
            bucket14to22: bucket14to22,
            bucketOver22: bucketOver22,
            stutter14Ms: stutter14Ms,
            stutter22Ms: stutter22Ms,
            mailboxSkips: mailboxSkips,
            enqueueCostP95Us: e.p95,
            displayHz: displayHz,
            displayMaxHz: displayMaxHz,
            vsyncP95Ms: v.p95,
            vsyncMaxMs: v.max,
            sampleCount: sampleCount
        )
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
    private let probeLock = NSLock()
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
    private var cadenceProbe = PresenterCadenceProbe()
    private var lastCadenceEmitTime: Double = 0

    var onFrameSizeChanged: (@Sendable (Int, Int) -> Void)?
    var onStaticOverlayChanged: (@Sendable (Bool, CGImage?) -> Void)?
    var onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)?
    var onCadenceSnapshot: (@Sendable (PresentCadenceStats) -> Void)?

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

        resetCadenceProbe()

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
                let t0 = CACurrentMediaTime()
                if !hidePrimary {
                    enqueueOnVideoQueue(pixelBuffer: pixelBuffer, isHdr: frame.isHdr)
                }
                let t1 = CACurrentMediaTime()
                onPresentedPixelBuffer?(pixelBuffer, frame.width, frame.height, frame.isHdr)
                if !isRewind {
                    recordPresentedFrameCadence(
                        atSeconds: t1,
                        frameSeq: frame.frameSeq,
                        enqueueDurationUs: (t1 - t0) * 1_000_000.0
                    )
                }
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

    func recordPresentedFrameCadence(atSeconds now: Double, frameSeq: UInt64, enqueueDurationUs: Double) {
        var emit: PresentCadenceStats?
        probeLock.lock()
        cadenceProbe.recordFrame(atSeconds: now, frameSeq: frameSeq, enqueueDurationUs: enqueueDurationUs)
        if now - lastCadenceEmitTime >= 0.5 {
            lastCadenceEmitTime = now
            emit = cadenceProbe.snapshot()
        }
        probeLock.unlock()
        if let emit {
            onCadenceSnapshot?(emit)
        }
    }

    func recordVsync(atSeconds now: Double, maxHz: Int) {
        var emit: PresentCadenceStats?
        probeLock.lock()
        cadenceProbe.recordVsync(atSeconds: now, maxHz: maxHz)
        if now - lastCadenceEmitTime >= 0.5 {
            lastCadenceEmitTime = now
            emit = cadenceProbe.snapshot()
        }
        probeLock.unlock()
        if let emit {
            onCadenceSnapshot?(emit)
        }
    }

    func resetCadenceProbe() {
        probeLock.lock()
        cadenceProbe.reset()
        lastCadenceEmitTime = CACurrentMediaTime()
        let emit = cadenceProbe.snapshot()
        probeLock.unlock()
        onCadenceSnapshot?(emit)
    }
}

@MainActor
private final class DisplayLinkProxy: NSObject {
    weak var owner: VideoSurfaceNSView?
    init(_ owner: VideoSurfaceNSView) {
        self.owner = owner
    }

    @objc func handleTick(_ link: CADisplayLink) {
        owner?.handleDisplayLinkTick(link)
    }
}

/// Zero-drop 120Hz/144Hz/360Hz hardware video host `NSView` backed by `AVSampleBufferDisplayLayer`
/// plus an optional lossless Static-RGB `CALayer` overlay.
public final class VideoSurfaceNSView: NSView {
    private let containerLayer = CALayer()
    private let displayLayer = AVSampleBufferDisplayLayer()
    private let staticOverlayLayer = CALayer()
    private nonisolated(unsafe) var presenter: OffMainVideoPresenter?
    private nonisolated(unsafe) var displayLink: CADisplayLink?
    private var displayLinkProxy: DisplayLinkProxy?
    private var frameSize: CGSize = .zero
    private var attachedSessionId: UInt64 = 0
    private var lastResetToken: UInt64 = 0

    public var onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)? {
        didSet { presenter?.onPresentedPixelBuffer = onPresentedPixelBuffer }
    }

    public var onCadenceSnapshot: (@MainActor (PresentCadenceStats) -> Void)?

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
        let link = displayLink
        displayLink = nil
        link?.invalidate()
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
        presenter?.onCadenceSnapshot = { stats in
            CFRunLoopPerformBlock(CFRunLoopGetMain(), CFRunLoopMode.commonModes.rawValue) {
                MainActor.assumeIsolated {
                    weakRef.value?.onCadenceSnapshot?(stats)
                }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        displayLink?.invalidate()
        displayLink = nil
        displayLinkProxy = nil
        guard window != nil else { return }
        // Read-only ProMotion observer: keep default preferredFrameRateRange so we measure
        // macOS's unmodified dynamic refresh rate alongside frame enqueue cadence.
        let proxy = DisplayLinkProxy(self)
        displayLinkProxy = proxy
        let link = self.displayLink(target: proxy, selector: #selector(DisplayLinkProxy.handleTick(_:)))
        link.add(to: .main, forMode: .common)
        displayLink = link
    }

    fileprivate func handleDisplayLinkTick(_ link: CADisplayLink) {
        let maxHz = window?.screen?.maximumFramesPerSecond ?? 60
        presenter?.recordVsync(atSeconds: link.timestamp, maxHz: maxHz)
    }

    public func syncCadenceResetToken(_ token: UInt64) {
        guard token != lastResetToken else { return }
        lastResetToken = token
        presenter?.resetCadenceProbe()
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
    public let cadenceResetToken: UInt64
    public let onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)?
    public let onCadenceSnapshot: (@MainActor (PresentCadenceStats) -> Void)?

    public init(
        bridge: EngineBridge,
        sessionId: UInt64,
        rewindMode: Bool,
        primaryLayerHidden: Bool = false,
        cadenceResetToken: UInt64 = 0,
        onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)? = nil,
        onCadenceSnapshot: (@MainActor (PresentCadenceStats) -> Void)? = nil
    ) {
        self.bridge = bridge
        self.sessionId = sessionId
        self.rewindMode = rewindMode
        self.primaryLayerHidden = primaryLayerHidden
        self.cadenceResetToken = cadenceResetToken
        self.onPresentedPixelBuffer = onPresentedPixelBuffer
        self.onCadenceSnapshot = onCadenceSnapshot
    }

    public func makeNSView(context: Context) -> VideoSurfaceNSView {
        let view = VideoSurfaceNSView(frame: .zero)
        view.onPresentedPixelBuffer = onPresentedPixelBuffer
        view.onCadenceSnapshot = onCadenceSnapshot
        view.syncCadenceResetToken(cadenceResetToken)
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
        nsView.onCadenceSnapshot = onCadenceSnapshot
        nsView.syncCadenceResetToken(cadenceResetToken)
        nsView.attach(
            bridge: bridge,
            sessionId: sessionId,
            rewindMode: rewindMode,
            primaryLayerHidden: primaryLayerHidden
        )
    }
}
