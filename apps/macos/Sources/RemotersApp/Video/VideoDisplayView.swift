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

/// Adaptive cadence pacer for native video presentation.
///
/// - `.lowestLatency`: Always presents immediately on arrival off the main thread (0 added delay).
/// - `.balanced`: Presents immediately after idle gaps (0 ms click/keystroke/start-of-drag lag),
///   then smooths active motion busts on an off-main-thread `DispatchSourceTimer` tuned to the
///   display refresh rate without stalling sub-120fps streams.
public struct AdaptiveVsyncPacer: Sendable {
    public private(set) var mode: FramePacingMode = .lowestLatency
    public private(set) var cadenceMs: Double = 1000.0 / 120.0

    private static let jitterCapacity = 60
    private var excessRing: [Double] = [Double](repeating: 0, count: jitterCapacity)
    private var excessNext: Int = 0
    private var excessCount: Int = 0

    private var excessVsyncTicks: Int = 0
    private var lastArrivalSeconds: Double?
    private var lastPresentedSeconds: Double = 0

    public init(mode: FramePacingMode = .lowestLatency) {
        self.mode = mode
    }

    public var targetDepth: Int {
        guard mode == .balanced else { return 1 }
        guard excessCount > 0 else { return 1 }
        var sorted = Array(excessRing[0..<excessCount])
        sorted.sort()
        let idx = min(excessCount - 1, max(0, ((excessCount * 90) + 99) / 100 - 1))
        let tailExcessMs = sorted[idx]
        if tailExcessMs <= 2.5 {
            return 1
        }
        if tailExcessMs <= 9.5 {
            return 2
        }
        return 3
    }

    public mutating func setMode(_ nextMode: FramePacingMode) {
        guard mode != nextMode else { return }
        mode = nextMode
        excessVsyncTicks = 0
    }

    public mutating func updateDisplayHz(_ maxHz: Int) {
        let clamped = max(30, min(360, maxHz))
        cadenceMs = 1000.0 / Double(clamped)
    }

    public mutating func reset() {
        excessNext = 0
        excessCount = 0
        excessVsyncTicks = 0
        lastArrivalSeconds = nil
        lastPresentedSeconds = 0
    }

    public mutating func observeArrival(
        atSeconds now: Double,
        queueDepthAfterPush: Int,
        hasPacerTimer: Bool
    ) -> (presentImmediately: Bool, dropOldestCount: Int) {
        if let prev = lastArrivalSeconds {
            let dtMs = (now - prev) * 1000.0
            if dtMs > 0.0 && dtMs <= PresenterCadenceProbe.idleGapThresholdMs {
                let excess = max(0.0, dtMs - cadenceMs)
                excessRing[excessNext] = excess
                excessNext = (excessNext + 1) % Self.jitterCapacity
                if excessCount < Self.jitterCapacity {
                    excessCount += 1
                }
            }
        }
        lastArrivalSeconds = now

        guard hasPacerTimer else {
            lastPresentedSeconds = now
            return (true, max(0, queueDepthAfterPush - 1))
        }

        switch mode {
        case .lowestLatency:
            lastPresentedSeconds = now
            return (true, max(0, queueDepthAfterPush - 1))

        case .balanced:
            let gapSincePresentMs = (now - lastPresentedSeconds) * 1000.0
            if queueDepthAfterPush == 1 && (lastPresentedSeconds == 0.0 || gapSincePresentMs >= cadenceMs * 1.5) {
                lastPresentedSeconds = now
                return (true, 0)
            }
            let cap = min(4, targetDepth + 1)
            let dropCount = max(0, queueDepthAfterPush - cap)
            return (false, dropCount)
        }
    }

    public mutating func onPacerTick(
        atSeconds now: Double,
        queueDepth: Int
    ) -> (shouldPresent: Bool, dropOldestBeforePresent: Int) {
        guard queueDepth > 0 else {
            excessVsyncTicks = 0
            return (false, 0)
        }

        switch mode {
        case .lowestLatency:
            lastPresentedSeconds = now
            return (true, max(0, queueDepth - 1))

        case .balanced:
            let target = targetDepth
            let drop: Int
            if queueDepth > target + 1 {
                drop = queueDepth - (target + 1)
                excessVsyncTicks = 0
            } else if queueDepth > target {
                excessVsyncTicks += 1
                if excessVsyncTicks >= 12 {
                    drop = 1
                    excessVsyncTicks = 0
                } else {
                    drop = 0
                }
            } else {
                drop = 0
                excessVsyncTicks = 0
            }

            lastPresentedSeconds = now
            return (true, drop)
        }
    }
}

/// Off-main-thread dedicated serial video presenter (zero-drop 120Hz/144Hz/360Hz invariant).
///
/// Driven by `RemotersEngineConfig.video_wake_callback` + an off-main-thread `DispatchSourceTimer`
/// onto a `.userInteractive` serial GCD queue — completely decoupled from `MainActor`, SwiftUI
/// `body` diffing, `CADisplayLink`, and `NSEventTrackingRunLoopMode` during `NSWindow` drag/resize.
private final class OffMainVideoPresenter: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.remoters.macos.video-present", qos: .userInteractive)
    private let stateLock = NSLock()
    private let probeLock = NSLock()
    private let renderer: AVSampleBufferVideoRenderer
    private weak var bridge: EngineBridge?
    private var sessionId: UInt64 = 0
    private var primaryLayerHidden: Bool = false
    private var framePacing: FramePacingMode = .lowestLatency
    private var probeEnabled: Bool = false
    private var videoWakeId: UUID?
    private var seqTracker = FrameSequenceTracker()
    private var lastOverlayGen: UInt64 = 0
    private var sampleSeq: Int64 = 1
    private var cachedKey: FormatDescCacheKey?
    private var cachedFormatDesc: CMVideoFormatDescription?
    private var drainScheduled = false
    private var pacer = AdaptiveVsyncPacer(mode: .lowestLatency)
    private var pacerQueue: [OwnedVideoFrame] = []
    private nonisolated(unsafe) var pacerTimer: DispatchSourceTimer?
    private var armedTimerIntervalNs: Int = 0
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
        pacerTimer?.cancel()
        pacerTimer = nil
        detach()
    }

    func attach(
        bridge: EngineBridge,
        sessionId: UInt64,
        rewindMode: Bool,
        primaryLayerHidden: Bool,
        framePacing: FramePacingMode,
        probeEnabled: Bool
    ) {
        stateLock.lock()
        let same = (self.bridge === bridge && self.sessionId == sessionId)
        let rewindChanged = (self.seqTracker.rewindMode != rewindMode)
        let hideChanged = (self.primaryLayerHidden != primaryLayerHidden)
        let pacingChanged = (self.framePacing != framePacing)
        let probeChanged = (self.probeEnabled != probeEnabled)
        self.seqTracker.setRewindMode(rewindMode)
        self.primaryLayerHidden = primaryLayerHidden
        self.framePacing = framePacing
        self.probeEnabled = probeEnabled
        stateLock.unlock()

        if probeChanged && probeEnabled {
            resetCadenceProbe()
        }

        if same {
            if pacingChanged || rewindChanged || hideChanged {
                queue.async { [weak self] in
                    guard let self else { return }
                    self.pacer.setMode(framePacing)
                    if framePacing == .lowestLatency || rewindMode {
                        if !self.pacerQueue.isEmpty {
                            if framePacing == .lowestLatency && !rewindMode, let latest = self.pacerQueue.last {
                                self.pacerQueue.removeAll(keepingCapacity: true)
                                self.presentFrameOnVideoQueue(latest, hidePrimary: primaryLayerHidden, isRewind: false, recordProbe: probeEnabled)
                            } else {
                                self.pacerQueue.removeAll(keepingCapacity: true)
                            }
                        }
                        self.disarmPacerTimerOnQueue()
                    }
                }
                triggerDrain()
            }
            return
        }
        detach()

        stateLock.lock()
        self.bridge = bridge
        self.sessionId = sessionId
        self.seqTracker.resetAll()
        self.seqTracker.setRewindMode(rewindMode)
        self.primaryLayerHidden = primaryLayerHidden
        self.framePacing = framePacing
        self.probeEnabled = probeEnabled
        self.lastOverlayGen = 0
        stateLock.unlock()

        if probeEnabled {
            resetCadenceProbe()
        }

        queue.async { [weak self] in
            guard let self else { return }
            self.cachedKey = nil
            self.cachedFormatDesc = nil
            self.pacerQueue.removeAll(keepingCapacity: true)
            self.disarmPacerTimerOnQueue()
            self.pacer.reset()
            self.pacer.setMode(framePacing)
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
        let hidePrimary = primaryLayerHidden
        let lastGen = lastOverlayGen
        let pacing = framePacing
        let recordProbe = probeEnabled
        stateLock.unlock()

        guard let b, sid != 0 else { return }

        pacer.setMode(pacing)

        if isRewind {
            if !pacerQueue.isEmpty {
                pacerQueue.removeAll(keepingCapacity: true)
            }
            disarmPacerTimerOnQueue()
            stateLock.lock()
            let lastSeq = seqTracker.currentLastSeq
            stateLock.unlock()
            if let frame = b.acquireRewindFrame(sessionId: sid, lastSeenSeq: lastSeq) {
                stateLock.lock()
                seqTracker.recordPresented(seq: frame.frameSeq, isRewind: true)
                stateLock.unlock()
                presentFrameOnVideoQueue(frame, hidePrimary: hidePrimary, isRewind: true, recordProbe: false)
            }
        } else {
            for _ in 0..<6 {
                stateLock.lock()
                let lastSeq = seqTracker.currentLastSeq
                stateLock.unlock()
                guard let frame = b.acquireVideoFrame(sessionId: sid, lastSeenSeq: lastSeq) else {
                    break
                }
                stateLock.lock()
                seqTracker.recordPresented(seq: frame.frameSeq, isRewind: false)
                stateLock.unlock()

                if pacing == .lowestLatency {
                    if !pacerQueue.isEmpty {
                        pacerQueue.removeAll(keepingCapacity: true)
                    }
                    disarmPacerTimerOnQueue()
                    presentFrameOnVideoQueue(frame, hidePrimary: hidePrimary, isRewind: false, recordProbe: recordProbe)
                } else {
                    let now = CACurrentMediaTime()
                    pacerQueue.append(frame)
                    let decision = pacer.observeArrival(
                        atSeconds: now,
                        queueDepthAfterPush: pacerQueue.count,
                        hasPacerTimer: true
                    )
                    if decision.dropOldestCount > 0 && !pacerQueue.isEmpty {
                        pacerQueue.removeFirst(min(decision.dropOldestCount, pacerQueue.count))
                    }
                    if decision.presentImmediately && !pacerQueue.isEmpty {
                        let toPresent = pacerQueue.removeFirst()
                        presentFrameOnVideoQueue(toPresent, hidePrimary: hidePrimary, isRewind: false, recordProbe: recordProbe)
                    }
                    if pacerQueue.isEmpty {
                        disarmPacerTimerOnQueue()
                    } else {
                        armPacerTimerIfNeededOnQueue()
                    }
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

    private func presentFrameOnVideoQueue(
        _ frame: OwnedVideoFrame,
        hidePrimary: Bool,
        isRewind: Bool,
        recordProbe: Bool
    ) {
        if frame.width > 0 && frame.height > 0 {
            onFrameSizeChanged?(frame.width, frame.height)
        }
        if let pixelBuffer = frame.pixelBuffer {
            if recordProbe && !isRewind {
                let t0 = CACurrentMediaTime()
                if !hidePrimary {
                    enqueueOnVideoQueue(pixelBuffer: pixelBuffer, isHdr: frame.isHdr)
                }
                let t1 = CACurrentMediaTime()
                onPresentedPixelBuffer?(pixelBuffer, frame.width, frame.height, frame.isHdr)
                recordPresentedFrameCadence(
                    atSeconds: t1,
                    frameSeq: frame.frameSeq,
                    enqueueDurationUs: (t1 - t0) * 1_000_000.0
                )
            } else {
                if !hidePrimary {
                    enqueueOnVideoQueue(pixelBuffer: pixelBuffer, isHdr: frame.isHdr)
                }
                onPresentedPixelBuffer?(pixelBuffer, frame.width, frame.height, frame.isHdr)
            }
        }
    }

    func updateDisplayMaxHz(_ maxHz: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            self.pacer.updateDisplayHz(maxHz)
            if !self.pacerQueue.isEmpty && self.pacer.mode == .balanced {
                self.armPacerTimerIfNeededOnQueue()
            }
        }
    }

    private func armPacerTimerIfNeededOnQueue() {
        let intervalNs = max(1_000_000, Int((pacer.cadenceMs * 1_000_000.0).rounded()))
        if let timer = pacerTimer {
            if armedTimerIntervalNs != intervalNs {
                armedTimerIntervalNs = intervalNs
                timer.schedule(
                    deadline: .now() + .nanoseconds(intervalNs),
                    repeating: .nanoseconds(intervalNs),
                    leeway: .microseconds(400)
                )
            }
            return
        }
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
        timer.setEventHandler { [weak self] in
            self?.processPacerTickOnVideoQueue()
        }
        armedTimerIntervalNs = intervalNs
        timer.schedule(
            deadline: .now() + .nanoseconds(intervalNs),
            repeating: .nanoseconds(intervalNs),
            leeway: .microseconds(400)
        )
        pacerTimer = timer
        timer.resume()
    }

    private func disarmPacerTimerOnQueue() {
        guard armedTimerIntervalNs != 0, let timer = pacerTimer else { return }
        armedTimerIntervalNs = 0
        timer.schedule(deadline: .distantFuture)
    }

    private func processPacerTickOnVideoQueue() {
        stateLock.lock()
        let hidePrimary = primaryLayerHidden
        let isRewind = seqTracker.rewindMode
        let pacing = framePacing
        let recordProbe = probeEnabled
        stateLock.unlock()

        guard !isRewind, pacing == .balanced else {
            pacerQueue.removeAll(keepingCapacity: true)
            disarmPacerTimerOnQueue()
            return
        }

        pacer.setMode(pacing)
        let now = CACurrentMediaTime()
        let decision = pacer.onPacerTick(atSeconds: now, queueDepth: pacerQueue.count)
        if decision.dropOldestBeforePresent > 0 && !pacerQueue.isEmpty {
            pacerQueue.removeFirst(min(decision.dropOldestBeforePresent, pacerQueue.count))
        }
        if decision.shouldPresent && !pacerQueue.isEmpty {
            let frame = pacerQueue.removeFirst()
            presentFrameOnVideoQueue(frame, hidePrimary: hidePrimary, isRewind: false, recordProbe: recordProbe)
        }
        if pacerQueue.isEmpty {
            disarmPacerTimerOnQueue()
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
    private var probeEnabled: Bool = false
    private var cachedScreenMaxHz: Int = 60
    private var vsyncIntervals = SampleRing120()
    private var lastVsyncTime: Double?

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
                    weakRef.value?.emitCadenceWithLocalVsync(stats)
                }
            }
            CFRunLoopWakeUp(CFRunLoopGetMain())
        }
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        updateDisplayLinkActivation()
    }

    private func updateDisplayLinkActivation() {
        let maxHz = window?.screen?.maximumFramesPerSecond ?? 60
        cachedScreenMaxHz = maxHz
        presenter?.updateDisplayMaxHz(maxHz)

        let shouldRun = (window != nil && probeEnabled)
        if !shouldRun {
            displayLink?.invalidate()
            displayLink = nil
            displayLinkProxy = nil
            return
        }
        if displayLink == nil {
            // Read-only ProMotion observer runs ONLY while Stats HUD probe is pinned.
            let proxy = DisplayLinkProxy(self)
            displayLinkProxy = proxy
            let link = self.displayLink(target: proxy, selector: #selector(DisplayLinkProxy.handleTick(_:)))
            link.add(to: .main, forMode: .common)
            displayLink = link
        }
    }

    fileprivate func handleDisplayLinkTick(_ link: CADisplayLink) {
        let now = link.timestamp
        if let prev = lastVsyncTime {
            let dtMs = (now - prev) * 1000.0
            if dtMs > 0.0 && dtMs <= PresenterCadenceProbe.idleGapThresholdMs {
                vsyncIntervals.push(dtMs)
            }
        }
        lastVsyncTime = now
    }

    private func emitCadenceWithLocalVsync(_ stats: PresentCadenceStats) {
        guard probeEnabled else { return }
        var merged = stats
        let v = vsyncIntervals.summary()
        merged.displayMaxHz = cachedScreenMaxHz
        if v.mean > 0.0 {
            merged.displayHz = 1000.0 / v.mean
            merged.vsyncP95Ms = v.p95
            merged.vsyncMaxMs = v.max
        }
        onCadenceSnapshot?(merged)
    }

    public func syncCadenceResetToken(_ token: UInt64) {
        guard token != lastResetToken else { return }
        lastResetToken = token
        vsyncIntervals.clear()
        lastVsyncTime = nil
        presenter?.resetCadenceProbe()
    }

    public func attach(
        bridge: EngineBridge,
        sessionId: UInt64,
        rewindMode: Bool,
        primaryLayerHidden: Bool = false,
        framePacing: FramePacingMode = .lowestLatency,
        probeEnabled: Bool = false
    ) {
        if attachedSessionId != sessionId {
            attachedSessionId = sessionId
            frameSize = .zero
            vsyncIntervals.clear()
            lastVsyncTime = nil
            applyStaticOverlay(active: false, image: nil)
        }
        if self.probeEnabled != probeEnabled {
            self.probeEnabled = probeEnabled
            updateDisplayLinkActivation()
        }
        isHidden = primaryLayerHidden
        presenter?.attach(
            bridge: bridge,
            sessionId: sessionId,
            rewindMode: rewindMode,
            primaryLayerHidden: primaryLayerHidden,
            framePacing: framePacing,
            probeEnabled: probeEnabled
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
        let maxHz = window?.screen?.maximumFramesPerSecond ?? cachedScreenMaxHz
        cachedScreenMaxHz = maxHz
        presenter?.updateDisplayMaxHz(maxHz)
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
    public let framePacing: FramePacingMode
    public let probeEnabled: Bool
    public let cadenceResetToken: UInt64
    public let onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)?
    public let onCadenceSnapshot: (@MainActor (PresentCadenceStats) -> Void)?

    public init(
        bridge: EngineBridge,
        sessionId: UInt64,
        rewindMode: Bool,
        primaryLayerHidden: Bool = false,
        framePacing: FramePacingMode = .lowestLatency,
        probeEnabled: Bool = false,
        cadenceResetToken: UInt64 = 0,
        onPresentedPixelBuffer: (@Sendable (CVPixelBuffer, Int, Int, Bool) -> Void)? = nil,
        onCadenceSnapshot: (@MainActor (PresentCadenceStats) -> Void)? = nil
    ) {
        self.bridge = bridge
        self.sessionId = sessionId
        self.rewindMode = rewindMode
        self.primaryLayerHidden = primaryLayerHidden
        self.framePacing = framePacing
        self.probeEnabled = probeEnabled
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
            primaryLayerHidden: primaryLayerHidden,
            framePacing: framePacing,
            probeEnabled: probeEnabled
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
            primaryLayerHidden: primaryLayerHidden,
            framePacing: framePacing,
            probeEnabled: probeEnabled
        )
    }
}
