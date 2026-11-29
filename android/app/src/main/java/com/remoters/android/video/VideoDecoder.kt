package com.remoters.android.video

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Choreographer
import android.view.Surface
import java.util.ArrayDeque
import java.util.Arrays
import java.util.LinkedHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlin.math.abs
import kotlin.math.ceil

class VideoDecoder {

    enum class FramePacingMode {
        LOWEST_LATENCY,
        BALANCED
    }

    data class VideoTelemetrySnapshot(
        val decodeMs: Double = 0.0,
        val decodeP95Ms: Double = 0.0,
        val queueMs: Double = 0.0,
        val queueP95Ms: Double = 0.0,
        val viewerMs: Double = 0.0,
        val viewerP95Ms: Double = 0.0,
        val viewerJitterMs: Double = 0.0,
        val droppedQueue: Long = 0L,
        val droppedDecoder: Long = 0L,
        val droppedPacer: Long = 0L,
        val presentIntervalP95Ms: Double = 0.0,
        val presentIntervalMaxMs: Double = 0.0,
        val presentStutters: Long = 0L,
        val presentQueueDepth: Int = 0,
        val jitterBufferTargetFrames: Int = 1,
        val rfiRecoveryFrames: Long = 0L
    ) {
        val totalDroppedFrames: Long
            get() = droppedQueue + droppedDecoder + droppedPacer
    }

    private val stateLock = Any()
    private val telemetryTracker = VideoTelemetryTracker()
    private var surface: Surface? = null
    private var requestedHdr: Boolean = false
    private var released: Boolean = false
    private var pendingKeyframe: EncodedFrame? = null
    private var activePipeline: DecoderPipeline? = null

    @Volatile
    var framePacingMode: FramePacingMode = FramePacingMode.LOWEST_LATENCY
        private set

    @Volatile
    var targetFps: Int = DEFAULT_TARGET_FPS
        private set

    @Volatile
    var averageDecodeMs: Double = 0.0
        private set

    fun telemetrySnapshot(): VideoTelemetrySnapshot = telemetryTracker.snapshot()

    @Volatile
    private var onOutputFormatChanged: ((width: Int, height: Int) -> Unit)? = null

    fun setOnOutputFormatChangedListener(listener: ((width: Int, height: Int) -> Unit)?) {
        onOutputFormatChanged = listener
    }

    fun setFramePacingMode(mode: FramePacingMode) {
        framePacingMode = mode
        val pipeline = synchronized(stateLock) { activePipeline }
        pipeline?.onFramePacingModeChanged(mode)
    }

    fun setTargetFps(fps: Int) {
        val clamped = fps.coerceIn(1, MAX_TARGET_FPS)
        targetFps = clamped
        val pipeline = synchronized(stateLock) { activePipeline }
        pipeline?.setTargetFps(clamped)
    }

    fun setHdr(enabled: Boolean) {
        synchronized(stateLock) {
            requestedHdr = enabled
        }
    }

    fun setSurface(newSurface: Surface?) {
        val oldPipeline: DecoderPipeline?
        val newPipeline: DecoderPipeline?
        val replay: EncodedFrame?
        synchronized(stateLock) {
            if (released) return
            if (surface === newSurface) return
            surface = newSurface
            oldPipeline = activePipeline
            activePipeline = null
            if (newSurface != null && newSurface.isValid) {
                newPipeline = DecoderPipeline(newSurface, targetFps)
                activePipeline = newPipeline
                replay = pendingKeyframe?.copyWithClonedData()
            } else {
                newPipeline = null
                replay = null
            }
        }

        // Shut down the previous pipeline outside stateLock so workers cannot deadlock on surface switches.
        oldPipeline?.shutdown()

        if (newPipeline != null) {
            newPipeline.start()
            if (replay != null) {
                newPipeline.enqueue(replay)
            }
        }
    }

    fun decodeFrame(
        codecType: Int,
        keyframe: Boolean,
        width: Int,
        height: Int,
        data: ByteArray,
        rfiRecovery: Boolean = false,
        hdr: Boolean = requestedHdr
    ) {
        if (width <= 0 || height <= 0 || data.isEmpty()) return

        val nowNs = System.nanoTime()
        val pipeline: DecoderPipeline?
        val frameCopy = data.copyOf()
        val frame = EncodedFrame(
            codecType = codecType,
            keyframe = keyframe,
            rfiRecovery = rfiRecovery,
            width = width,
            height = height,
            hdr = hdr,
            data = frameCopy,
            receivedNs = nowNs
        )

        synchronized(stateLock) {
            if (released) return
            // Only cache true random-access IDR frames for cold-start surface replay;
            // RFI recovery P-frames depend on prior DPB state and cannot bootstrap a fresh decoder.
            if (keyframe) {
                pendingKeyframe = frame.copyWithClonedData()
            }
            val activeSurface = surface
            pipeline = if (activeSurface != null && activeSurface.isValid) activePipeline else null
        }

        // Non-blocking enqueue so MediaCodec never stalls the Rust QUIC/UDP JNI thread.
        pipeline?.enqueue(frame)
    }

    fun release() {
        val oldPipeline: DecoderPipeline?
        synchronized(stateLock) {
            released = true
            surface = null
            pendingKeyframe = null
            requestedHdr = false
            oldPipeline = activePipeline
            activePipeline = null
        }
        oldPipeline?.shutdown()
    }

    private fun recordDecodeLatencyMs(elapsedMs: Double) {
        val prev = averageDecodeMs
        averageDecodeMs = if (prev <= 0.0) elapsedMs else prev * 0.8 + elapsedMs * 0.2
    }

    private inner class DecoderPipeline(
        private val targetSurface: Surface,
        initialTargetFps: Int
    ) {
        private val inputQueue = FrameInputQueue(INPUT_QUEUE_CAPACITY)
        private val ptsClock = MonotonicPtsClock()
        private val timingTracker = DecodeTimingTracker(MAX_TRACKED_SUBMIT_TIMES)
        private val stopping = AtomicBoolean(false)

        // Strict lock ordering: never nest codecRenderLock and presentLock.
        private val codecRenderLock = Any()
        private val presentLock = ReentrantLock()
        private val presentCondition = presentLock.newCondition()
        private val presentQueue = AdaptivePresentQueue<ReadyOutputBuffer>(initialTargetFps)
        private var presentClosed = false
        private var vsyncPending = false
        private var choreographerScheduled = false
        private var pipelineTargetFps = initialTargetFps.coerceIn(1, MAX_TARGET_FPS)

        private val mainHandler: Handler? = runCatching {
            Looper.getMainLooper()?.let { Handler(it) }
        }.getOrNull()

        private val choreographerCallback = Choreographer.FrameCallback {
            presentLock.withLock {
                choreographerScheduled = false
                if (!presentClosed) {
                    vsyncPending = true
                    presentCondition.signal()
                }
            }
        }

        private var codec: MediaCodec? = null
        private var currentCodecType: Int = -1
        private var currentWidth: Int = 0
        private var currentHeight: Int = 0
        private var currentHdr: Boolean = false
        private var awaitingKeyframe: Boolean = true

        @Volatile
        private var outputRunning: AtomicBoolean? = null
        private var outputThread: Thread? = null
        @Volatile
        private var presentRunning: AtomicBoolean? = null
        private var presentThread: Thread? = null
        @Volatile
        private var inputThread: Thread? = null

        fun start() {
            val thread = Thread({ runInputLoop() }, "VideoDecodeInput").apply {
                isDaemon = true
                priority = Thread.MAX_PRIORITY - 1
            }
            inputThread = thread
            thread.start()
        }

        fun setTargetFps(fps: Int) {
            val clamped = fps.coerceIn(1, MAX_TARGET_FPS)
            presentLock.withLock {
                pipelineTargetFps = clamped
                presentQueue.setTargetFps(clamped)
            }
        }

        fun onFramePacingModeChanged(mode: FramePacingMode) {
            presentLock.withLock {
                if (mode == FramePacingMode.LOWEST_LATENCY && presentQueue.hasPending()) {
                    presentCondition.signal()
                } else if (mode == FramePacingMode.BALANCED && presentQueue.hasPending()) {
                    scheduleChoreographerIfNeededLocked()
                    presentCondition.signal()
                }
            }
        }

        fun enqueue(frame: EncodedFrame) {
            if (stopping.get()) return
            val dropped = inputQueue.enqueue(frame)
            if (dropped > 0) {
                telemetryTracker.recordQueueDrop(dropped)
            }
        }

        fun shutdown() {
            if (!stopping.compareAndSet(false, true)) {
                return
            }
            inputQueue.close()
            outputRunning?.set(false)
            presentRunning?.set(false)
            wakePresentForClose()
            val thread = inputThread
            if (thread != null && thread !== Thread.currentThread()) {
                try {
                    thread.join(SHUTDOWN_JOIN_TIMEOUT_MS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
                if (thread.isAlive) {
                    thread.interrupt()
                }
            }
        }

        private fun wakePresentForClose() {
            presentLock.withLock {
                presentClosed = true
                vsyncPending = true
                presentCondition.signalAll()
            }
            mainHandler?.post {
                runCatching {
                    Choreographer.getInstance().removeFrameCallback(choreographerCallback)
                }
            }
        }

        private fun scheduleChoreographerIfNeededLocked() {
            if (choreographerScheduled || presentClosed) return
            val handler = mainHandler ?: return
            choreographerScheduled = true
            val posted = handler.post {
                val shouldPost = presentLock.withLock {
                    if (presentClosed) {
                        choreographerScheduled = false
                        false
                    } else {
                        true
                    }
                }
                if (!shouldPost) return@post
                try {
                    Choreographer.getInstance().postFrameCallback(choreographerCallback)
                } catch (_: Exception) {
                    presentLock.withLock {
                        choreographerScheduled = false
                        presentCondition.signal()
                    }
                }
            }
            if (!posted) {
                choreographerScheduled = false
            }
        }

        private fun runInputLoop() {
            try {
                while (!stopping.get()) {
                    val frame = inputQueue.pollBlocking() ?: break
                    if (stopping.get() || !targetSurface.isValid) break
                    feedFrame(frame)
                }
            } finally {
                releaseCodec()
            }
        }

        private fun feedFrame(frame: EncodedFrame) {
            val needsReconfigure =
                codec == null ||
                    currentCodecType != frame.codecType ||
                    currentWidth != frame.width ||
                    currentHeight != frame.height ||
                    currentHdr != frame.hdr

            if (needsReconfigure) {
                if (!frame.keyframe) {
                    awaitingKeyframe = true
                    return
                }
                if (!configureCodec(frame.codecType, frame.width, frame.height, frame.hdr)) {
                    awaitingKeyframe = true
                    return
                }
            }

            // RFI recovery P-frames reference an older intact DPB entry on the running MediaCodec,
            // so allow them through without forcing an IDR keyframe or resetting the decoder.
            if (awaitingKeyframe && !frame.keyframe && !frame.rfiRecovery) {
                return
            }

            val activeCodec = codec ?: return
            try {
                val inputIndex = activeCodec.dequeueInputBuffer(INPUT_TIMEOUT_US)
                if (inputIndex < 0) {
                    telemetryTracker.recordDecoderDrop()
                    if (frame.keyframe) {
                        awaitingKeyframe = true
                    }
                    return
                }
                val inputBuffer = activeCodec.getInputBuffer(inputIndex)
                if (inputBuffer == null) {
                    telemetryTracker.recordDecoderDrop()
                    if (frame.keyframe) {
                        awaitingKeyframe = true
                    }
                    return
                }
                inputBuffer.clear()
                if (inputBuffer.capacity() < frame.data.size) {
                    activeCodec.queueInputBuffer(inputIndex, 0, 0, 0L, 0)
                    telemetryTracker.recordDecoderDrop()
                    if (frame.keyframe) {
                        awaitingKeyframe = true
                    }
                    return
                }
                inputBuffer.put(frame.data)
                val ptsUs = ptsClock.nextPtsUs()
                val submitNs = System.nanoTime()
                val receivedNs = if (frame.receivedNs > 0L) frame.receivedNs else submitNs
                if (frame.receivedNs > 0L) {
                    val queueWaitUs = (submitNs - frame.receivedNs).coerceAtLeast(0L) / 1_000L
                    telemetryTracker.recordQueueWaitUs(queueWaitUs)
                }
                timingTracker.recordSubmit(
                    ptsUs = ptsUs,
                    nowNs = submitNs,
                    receivedNs = receivedNs,
                    encodedBytes = frame.data.size
                )
                // Only set BUFFER_FLAG_KEY_FRAME on true IDR keyframes; RFI recovery frames are
                // inter-coded P-frames referencing an older DPB frame.
                val flags = if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                activeCodec.queueInputBuffer(inputIndex, 0, frame.data.size, ptsUs, flags)
                if (frame.rfiRecovery) {
                    telemetryTracker.recordRfiRecovery()
                }
                if (frame.keyframe || frame.rfiRecovery) {
                    awaitingKeyframe = false
                }
            } catch (e: Exception) {
                if (!stopping.get()) {
                    Log.w(TAG, "MediaCodec input error, resetting decoder", e)
                }
                telemetryTracker.recordDecoderDrop()
                releaseCodec()
                awaitingKeyframe = true
            }
        }

        private fun configureCodec(
            codecType: Int,
            width: Int,
            height: Int,
            hdr: Boolean
        ): Boolean {
            releaseCodec()
            val mime = mimeForCodec(codecType)
            return try {
                val attempt = configureWithTieredFallback(
                    configureFullLowLatency = {
                        createAndStartCodec(
                            mime = mime,
                            width = width,
                            height = height,
                            hdr = hdr,
                            includeOperatingRate = true,
                            includeVendorKeys = true
                        )
                    },
                    configureOperatingRateOnly = {
                        createAndStartCodec(
                            mime = mime,
                            width = width,
                            height = height,
                            hdr = hdr,
                            includeOperatingRate = true,
                            includeVendorKeys = false
                        )
                    },
                    configureStandardFallback = {
                        createAndStartCodec(
                            mime = mime,
                            width = width,
                            height = height,
                            hdr = hdr,
                            includeOperatingRate = false,
                            includeVendorKeys = false
                        )
                    },
                    onTierFailure = { tier, error ->
                        Log.w(
                            TAG,
                            "MediaCodec low-latency config tier $tier rejected for $mime ${width}x$height, falling back",
                            error
                        )
                    }
                )
                val instance = attempt.value
                synchronized(codecRenderLock) {
                    codec = instance
                }
                currentCodecType = codecType
                currentWidth = width
                currentHeight = height
                currentHdr = hdr
                awaitingKeyframe = false
                startPresentThread(instance)
                startOutputThread(instance)
                true
            } catch (e: Exception) {
                Log.e(TAG, "Failed to configure $mime decoder for ${width}x$height (hdr=$hdr)", e)
                releaseCodec()
                false
            }
        }

        private fun createAndStartCodec(
            mime: String,
            width: Int,
            height: Int,
            hdr: Boolean,
            includeOperatingRate: Boolean,
            includeVendorKeys: Boolean
        ): MediaCodec {
            val format = buildMediaFormat(
                mime = mime,
                width = width,
                height = height,
                hdr = hdr,
                includeOperatingRate = includeOperatingRate,
                includeVendorKeys = includeVendorKeys
            )
            val instance = createDecoderForMime(mime)
            try {
                instance.configure(format, targetSurface, null, 0)
                instance.setVideoScalingMode(MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT)
                instance.start()
                return instance
            } catch (e: Exception) {
                safeReleaseCodec(instance)
                throw e
            }
        }

        private fun startPresentThread(activeCodec: MediaCodec) {
            presentLock.withLock {
                presentQueue.clear()
                presentQueue.setTargetFps(pipelineTargetFps)
                presentClosed = false
                vsyncPending = false
                choreographerScheduled = false
            }
            val running = AtomicBoolean(true)
            presentRunning = running
            val thread = Thread({ runPresentLoop(activeCodec, running) }, "VideoPresent").apply {
                isDaemon = true
                priority = Thread.MAX_PRIORITY - 1
            }
            presentThread = thread
            thread.start()
        }

        private fun stopPresentThread() {
            val running = presentRunning
            val thread = presentThread
            presentRunning = null
            presentThread = null
            running?.set(false)
            wakePresentForClose()
            if (thread != null && thread !== Thread.currentThread()) {
                try {
                    thread.join(SHUTDOWN_JOIN_TIMEOUT_MS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
                if (thread.isAlive) {
                    thread.interrupt()
                }
            }
            // Discard any remaining queued descriptors; MediaCodec release immediately follows.
            presentLock.withLock {
                presentQueue.clear()
                choreographerScheduled = false
            }
        }

        private fun startOutputThread(activeCodec: MediaCodec) {
            val running = AtomicBoolean(true)
            outputRunning = running
            val thread = Thread({ runOutputLoop(activeCodec, running) }, "VideoDecodeOutput").apply {
                isDaemon = true
                priority = Thread.MAX_PRIORITY - 1
            }
            outputThread = thread
            thread.start()
        }

        private fun stopOutputThread() {
            val running = outputRunning
            val thread = outputThread
            outputRunning = null
            outputThread = null
            running?.set(false)
            if (thread != null && thread !== Thread.currentThread()) {
                try {
                    thread.join(SHUTDOWN_JOIN_TIMEOUT_MS)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
                if (thread.isAlive) {
                    thread.interrupt()
                }
            }
        }

        private fun releaseBufferSafely(activeCodec: MediaCodec, index: Int, render: Boolean): Boolean {
            synchronized(codecRenderLock) {
                if (codec !== activeCodec) return false
                return try {
                    activeCodec.releaseOutputBuffer(index, render)
                    true
                } catch (_: Exception) {
                    false
                }
            }
        }

        private fun runPresentLoop(activeCodec: MediaCodec, running: AtomicBoolean) {
            while (running.get() && !stopping.get()) {
                val popResult: AdaptivePresentQueue.PopResult<ReadyOutputBuffer>
                val currentFps: Int
                presentLock.withLock {
                    while (!presentQueue.hasPending() && running.get() && !stopping.get() && !presentClosed) {
                        try {
                            presentCondition.await()
                        } catch (_: InterruptedException) {
                            Thread.currentThread().interrupt()
                            return
                        }
                    }
                    if (!running.get() || stopping.get() || presentClosed) {
                        return
                    }
                    val mode = framePacingMode
                    if (mode == FramePacingMode.BALANCED && !vsyncPending) {
                        scheduleChoreographerIfNeededLocked()
                        val fallbackWaitNs = (presentQueue.cadenceNs() * 2L)
                            .coerceIn(PRESENT_MIN_WAIT_NS, BALANCED_MAX_PRIME_WAIT_NS)
                        try {
                            presentCondition.awaitNanos(fallbackWaitNs)
                        } catch (_: InterruptedException) {
                            Thread.currentThread().interrupt()
                            return
                        }
                    }
                    if (!running.get() || stopping.get() || presentClosed) {
                        return
                    }
                    vsyncPending = false
                    val effectiveMode = framePacingMode
                    val nowNs = System.nanoTime()
                    popResult = presentQueue.popForVsync(effectiveMode, nowNs)
                    currentFps = pipelineTargetFps
                    if (popResult.hasMore && effectiveMode == FramePacingMode.BALANCED) {
                        scheduleChoreographerIfNeededLocked()
                    }
                }

                // Release all trimmed/dropped output buffers outside presentLock.
                for (dropped in popResult.droppedItems) {
                    releaseBufferSafely(activeCodec, dropped.index, false)
                    telemetryTracker.recordPacerDrop()
                }

                val toRender = popResult.frame
                if (toRender != null) {
                    val presentNs = System.nanoTime()
                    val rendered = releaseBufferSafely(activeCodec, toRender.index, true)
                    if (rendered) {
                        if (toRender.hasTiming) {
                            val viewerTotalUs = if (toRender.receivedNs > 0L) {
                                ((presentNs - toRender.receivedNs).coerceAtLeast(0L) / 1_000L)
                                    .coerceAtLeast(toRender.decodeUs)
                            } else {
                                toRender.decodeUs
                            }
                            recordDecodeLatencyMs(toRender.decodeUs / 1_000.0)
                            telemetryTracker.recordFrameDecoded(
                                decodeUs = toRender.decodeUs,
                                viewerTotalUs = viewerTotalUs
                            )
                        }
                        telemetryTracker.recordPresentInterval(presentNs, currentFps)
                    }
                }
                telemetryTracker.recordPresentQueueState(
                    depth = popResult.remainingDepth,
                    targetFrames = popResult.targetFrames
                )
            }
        }

        private fun runOutputLoop(activeCodec: MediaCodec, running: AtomicBoolean) {
            val info = MediaCodec.BufferInfo()
            val readyBuffers = ArrayList<ReadyOutputBuffer>(4)
            val timingOut = LongArray(4)
            while (running.get() && !stopping.get()) {
                try {
                    val firstIndex = activeCodec.dequeueOutputBuffer(info, OUTPUT_POLL_TIMEOUT_US)
                    if (firstIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        notifyOutputFormat(activeCodec)
                        continue
                    }
                    if (firstIndex < 0) {
                        continue
                    }
                    readyBuffers.clear()
                    readyBuffers.add(captureReadyBuffer(firstIndex, info.size, info.presentationTimeUs, timingOut))

                    // Drain any additional immediately-ready frames so frame pacing sees the full burst.
                    while (running.get() && !stopping.get()) {
                        val nextIndex = activeCodec.dequeueOutputBuffer(info, 0L)
                        if (nextIndex >= 0) {
                            readyBuffers.add(
                                captureReadyBuffer(nextIndex, info.size, info.presentationTimeUs, timingOut)
                            )
                        } else if (nextIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            notifyOutputFormat(activeCodec)
                        } else {
                            break
                        }
                    }

                    val mode = framePacingMode
                    if (mode == FramePacingMode.LOWEST_LATENCY) {
                        // Drain any stale frames if we just switched from BALANCED to LOWEST_LATENCY.
                        val leftover = drainPresentQueueOnModeSwitch()
                        for (stale in leftover) {
                            releaseBufferSafely(activeCodec, stale.index, false)
                            telemetryTracker.recordPacerDrop()
                        }

                        val decisions = selectRenderDecisions(readyBuffers.size, mode)
                        val currentFps = targetFps
                        for (i in readyBuffers.indices) {
                            val buf = readyBuffers[i]
                            val render = decisions[i] && buf.size > 0
                            val presentNs = System.nanoTime()
                            val releasedOk = releaseBufferSafely(activeCodec, buf.index, render)
                            if (render && releasedOk) {
                                if (buf.hasTiming) {
                                    recordDecodeLatencyMs(buf.decodeUs / 1_000.0)
                                    telemetryTracker.recordFrameDecoded(
                                        decodeUs = buf.decodeUs,
                                        viewerTotalUs = buf.viewerTotalUs
                                    )
                                }
                                telemetryTracker.recordPresentInterval(presentNs, currentFps)
                            } else if (!render && buf.size > 0) {
                                telemetryTracker.recordPacerDrop()
                            }
                        }
                        telemetryTracker.recordPresentQueueState(depth = 0, targetFrames = 1)
                    } else {
                        // BALANCED mode: push decoded buffers into AdaptivePresentQueue for
                        // Choreographer-paced vsync presentation with adaptive jitter buffer,
                        // trim hysteresis, clock-drift drain, and low-motion eviction preference.
                        var evictedToRelease: List<ReadyOutputBuffer>? = null
                        var lastDepth = 0
                        var lastTarget = 1
                        val nowNs = System.nanoTime()
                        presentLock.withLock {
                            if (presentClosed) {
                                evictedToRelease = readyBuffers.toList()
                            } else {
                                var evictedAccum: MutableList<ReadyOutputBuffer>? = null
                                var shouldSignal = false
                                for (buf in readyBuffers) {
                                    if (buf.size <= 0) {
                                        if (evictedAccum == null) evictedAccum = ArrayList(2)
                                        evictedAccum.add(buf)
                                        continue
                                    }
                                    val pushRes = presentQueue.push(
                                        frame = buf,
                                        encodedBytes = buf.encodedBytes,
                                        mode = FramePacingMode.BALANCED,
                                        nowNs = nowNs
                                    )
                                    if (pushRes.evicted.isNotEmpty()) {
                                        if (evictedAccum == null) evictedAccum = ArrayList(2)
                                        evictedAccum.addAll(pushRes.evicted)
                                    }
                                    lastDepth = pushRes.depth
                                    lastTarget = pushRes.targetFrames
                                    if (pushRes.becameNonEmpty) {
                                        shouldSignal = true
                                    }
                                }
                                if (presentQueue.hasPending()) {
                                    scheduleChoreographerIfNeededLocked()
                                    if (shouldSignal) {
                                        presentCondition.signal()
                                    }
                                }
                                evictedToRelease = evictedAccum
                            }
                        }
                        evictedToRelease?.forEach { evicted ->
                            releaseBufferSafely(activeCodec, evicted.index, false)
                            if (evicted.size > 0) {
                                telemetryTracker.recordPacerDrop()
                            }
                        }
                        telemetryTracker.recordPresentQueueState(
                            depth = lastDepth,
                            targetFrames = lastTarget
                        )
                    }
                } catch (e: Exception) {
                    if (running.get() && !stopping.get()) {
                        Log.w(TAG, "MediaCodec output drain error", e)
                    }
                    break
                }
            }
        }

        private fun drainPresentQueueOnModeSwitch(): List<ReadyOutputBuffer> {
            return presentLock.withLock {
                if (!presentQueue.hasPending()) {
                    emptyList()
                } else {
                    presentQueue.drainAll()
                }
            }
        }

        private fun captureReadyBuffer(
            index: Int,
            size: Int,
            ptsUs: Long,
            timingOut: LongArray
        ): ReadyOutputBuffer {
            val nowNs = System.nanoTime()
            val hasTiming = timingTracker.completeDetailed(ptsUs, nowNs, timingOut)
            return ReadyOutputBuffer(
                index = index,
                size = size,
                ptsUs = ptsUs,
                decodeUs = if (hasTiming) timingOut[0] else 0L,
                viewerTotalUs = if (hasTiming) timingOut[1] else 0L,
                receivedNs = if (hasTiming) timingOut[2] else 0L,
                encodedBytes = if (hasTiming) timingOut[3].toInt() else 0,
                hasTiming = hasTiming
            )
        }

        private fun notifyOutputFormat(activeCodec: MediaCodec) {
            val outputFormat = runCatching { activeCodec.outputFormat }.getOrNull() ?: return
            val dims = extractOutputFormatDimensions(outputFormat) ?: return
            onOutputFormatChanged?.invoke(dims.first, dims.second)
        }

        private fun releaseCodec() {
            stopOutputThread()
            stopPresentThread()
            timingTracker.clear()
            val existing: MediaCodec?
            synchronized(codecRenderLock) {
                existing = codec
                codec = null
            }
            currentCodecType = -1
            currentWidth = 0
            currentHeight = 0
            currentHdr = false
            if (existing != null) {
                safeReleaseCodec(existing)
            }
        }
    }

    private fun buildMediaFormat(
        mime: String,
        width: Int,
        height: Int,
        hdr: Boolean,
        includeOperatingRate: Boolean,
        includeVendorKeys: Boolean
    ): MediaFormat {
        return MediaFormat.createVideoFormat(mime, width, height).apply {
            val integerKeys = buildLowLatencyIntegerKeys(
                apiLevel = Build.VERSION.SDK_INT,
                includeOperatingRate = includeOperatingRate,
                includeVendorKeys = includeVendorKeys
            )
            for ((key, value) in integerKeys) {
                setInteger(key, value)
            }
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, width * height)
            if (hdr) {
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_ST2084)
                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            }
        }
    }

    private fun createDecoderForMime(mime: String): MediaCodec {
        val preferredName = selectPreferredDecoderName(mime, listDecoderCandidates())
        if (preferredName != null) {
            try {
                return MediaCodec.createByCodecName(preferredName)
            } catch (e: Exception) {
                Log.w(TAG, "Failed to open preferred decoder $preferredName for $mime, falling back", e)
            }
        }
        return MediaCodec.createDecoderByType(mime)
    }

    private fun safeReleaseCodec(instance: MediaCodec) {
        try {
            instance.stop()
        } catch (_: Exception) {
        }
        try {
            instance.release()
        } catch (_: Exception) {
        }
    }

    internal data class EncodedFrame(
        val codecType: Int,
        val keyframe: Boolean,
        val width: Int,
        val height: Int,
        val hdr: Boolean,
        val data: ByteArray,
        val receivedNs: Long = 0L,
        val rfiRecovery: Boolean = false
    ) {
        fun copyWithClonedData(): EncodedFrame = copy(data = data.copyOf())
    }

    private data class ReadyOutputBuffer(
        val index: Int,
        val size: Int,
        val ptsUs: Long,
        val decodeUs: Long = 0L,
        val viewerTotalUs: Long = 0L,
        val receivedNs: Long = 0L,
        val encodedBytes: Int = 0,
        val hasTiming: Boolean = false
    )

    internal class FrameInputQueue(capacity: Int = INPUT_QUEUE_CAPACITY) {
        private val maxCapacity = capacity.coerceAtLeast(1)
        private val lock = ReentrantLock()
        private val available = lock.newCondition()
        private val deque = ArrayDeque<EncodedFrame>(maxCapacity)
        private var closed = false

        fun enqueue(frame: EncodedFrame): Int = lock.withLock {
            if (closed) return 0
            var dropped = 0
            if (frame.keyframe) {
                if (deque.isNotEmpty()) {
                    dropped = deque.size
                    deque.clear()
                }
                deque.addLast(frame)
            } else {
                if (deque.size >= maxCapacity) {
                    val head = deque.peekFirst()
                    // Preserve a pending keyframe at head so decoder startup is not corrupted.
                    if (head?.keyframe == true) {
                        if (frame.rfiRecovery) {
                            // Never drop an RFI recovery frame if we can drop a trailing non-keyframe.
                            if (deque.size > 1) {
                                deque.removeLast()
                                dropped = 1
                            } else {
                                dropped = 1
                                return@withLock dropped
                            }
                        } else {
                            dropped = 1
                            return@withLock dropped
                        }
                    } else if (head?.rfiRecovery == true && !frame.rfiRecovery) {
                        // Preserve a pending RFI recovery frame over regular P-frames.
                        dropped = 1
                        return@withLock dropped
                    } else {
                        deque.removeFirst()
                        dropped = 1
                    }
                }
                deque.addLast(frame)
            }
            available.signal()
            dropped
        }

        fun pollBlocking(): EncodedFrame? = lock.withLock {
            while (deque.isEmpty() && !closed) {
                try {
                    available.await()
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                    return null
                }
            }
            if (closed && deque.isEmpty()) return null
            deque.pollFirst()
        }

        fun pollNow(): EncodedFrame? = lock.withLock {
            deque.pollFirst()
        }

        fun size(): Int = lock.withLock { deque.size }

        fun close() = lock.withLock {
            closed = true
            deque.clear()
            available.signalAll()
        }
    }

    internal class ArrivalJitterEstimator {
        private var lastArrivalNs: Long = 0L
        private val excessUs = LongArray(JITTER_RING_CAPACITY)
        private val sortedScratch = LongArray(JITTER_RING_CAPACITY)
        private var len = 0
        private var next = 0

        fun observe(nowNs: Long, cadenceNs: Long) {
            val prev = lastArrivalNs
            lastArrivalNs = nowNs
            if (prev == 0L) return
            val dtNs = (nowNs - prev).coerceAtLeast(0L)
            if (dtNs > ARRIVAL_IDLE_RESET_NS) return
            val excess = (dtNs - cadenceNs).coerceAtLeast(0L) / 1_000L
            excessUs[next] = excess
            next = (next + 1) % JITTER_RING_CAPACITY
            if (len < JITTER_RING_CAPACITY) {
                len++
            }
        }

        fun tailExcessMs(): Double {
            if (len == 0) return 0.0
            System.arraycopy(excessUs, 0, sortedScratch, 0, len)
            Arrays.sort(sortedScratch, 0, len)
            val idx = if (len >= 8) len - 2 else len - 1
            return sortedScratch[idx].toDouble() / 1_000.0
        }

        fun reset() {
            lastArrivalNs = 0L
            len = 0
            next = 0
        }
    }

    internal class ClockDriftEstimator {
        private var arrivalsSinceVsync = 0
        private var smoothedDepthExcess = 0.0
        private var smoothedImbalance = 0.0
        private var sustainedPositiveVsyncs = 0
        private var sustainedSurplusVsyncs = 0

        fun reset() {
            arrivalsSinceVsync = 0
            smoothedDepthExcess = 0.0
            smoothedImbalance = 0.0
            sustainedPositiveVsyncs = 0
            sustainedSurplusVsyncs = 0
        }

        fun recordArrival() {
            arrivalsSinceVsync++
        }

        fun observeVsync(queueLen: Int, target: Int): Boolean {
            val arrivals = arrivalsSinceVsync
            arrivalsSinceVsync = 0

            val imbalance = arrivals.toDouble() - 1.0
            smoothedImbalance = smoothedImbalance * (1.0 - DRIFT_IMBALANCE_EWMA_ALPHA) +
                imbalance * DRIFT_IMBALANCE_EWMA_ALPHA

            val depthExcess = queueLen.toDouble() - target.toDouble()
            smoothedDepthExcess = smoothedDepthExcess * (1.0 - DRIFT_DEPTH_EWMA_ALPHA) +
                depthExcess * DRIFT_DEPTH_EWMA_ALPHA

            if (queueLen > target && arrivals > 0) {
                sustainedSurplusVsyncs = (sustainedSurplusVsyncs + 1).coerceAtMost(255)
            } else {
                sustainedSurplusVsyncs = 0
            }

            val driftReady = if (
                queueLen > target &&
                arrivals > 0 &&
                smoothedDepthExcess >= DRIFT_TRIM_EXCESS_THRESHOLD &&
                smoothedImbalance >= 0.0
            ) {
                sustainedPositiveVsyncs = (sustainedPositiveVsyncs + 1).coerceAtMost(255)
                sustainedPositiveVsyncs >= DRIFT_TRIM_HYSTERESIS_VSYNCS
            } else {
                sustainedPositiveVsyncs = 0
                false
            }

            return driftReady || sustainedSurplusVsyncs >= STEADY_SURPLUS_TRIM_VSYNCS
        }

        fun onTrim() {
            smoothedDepthExcess = (smoothedDepthExcess - 1.0).coerceAtLeast(0.0)
            sustainedPositiveVsyncs = 0
            sustainedSurplusVsyncs = 0
        }
    }

    internal class AdaptivePresentQueue<T>(targetFps: Int = DEFAULT_TARGET_FPS) {
        data class PushResult<T>(
            val evicted: List<T>,
            val becameNonEmpty: Boolean,
            val depth: Int,
            val targetFrames: Int
        )

        data class PopResult<T>(
            val frame: T?,
            val droppedItems: List<T>,
            val hasMore: Boolean,
            val remainingDepth: Int,
            val targetFrames: Int
        )

        private data class QueuedFrame<T>(
            val frame: T,
            val encodedBytes: Int
        )

        private val queue = ArrayList<QueuedFrame<T>>(PRESENT_QUEUE_CAPACITY + 2)
        private var cadenceNs: Long = 1_000_000_000L / targetFps.coerceIn(1, MAX_TARGET_FPS).toLong()
        private val jitter = ArrivalJitterEstimator()
        private val drift = ClockDriftEstimator()
        private var avgFrameBytes = 0.0
        private var priming = false
        private var primeStartedNs = 0L
        private var excessVsyncs = 0

        fun cadenceNs(): Long = cadenceNs

        fun setTargetFps(targetFps: Int) {
            val fps = targetFps.coerceIn(1, MAX_TARGET_FPS).toLong()
            cadenceNs = 1_000_000_000L / fps
        }

        fun targetFrames(mode: FramePacingMode): Int = when (mode) {
            FramePacingMode.LOWEST_LATENCY -> 1
            FramePacingMode.BALANCED -> {
                val cadenceMs = (cadenceNs.toDouble() / 1_000_000.0).coerceAtLeast(1.0)
                val jitterMs = jitter.tailExcessMs()
                val bufferedMs = if (jitterMs > 3.0) {
                    (jitterMs + 2.0).coerceAtMost(34.0)
                } else {
                    jitterMs.coerceAtLeast(1.0)
                }
                ceil(bufferedMs / cadenceMs).toInt().coerceIn(
                    BALANCED_MIN_TARGET_FRAMES,
                    BALANCED_MAX_TARGET_FRAMES
                )
            }
        }

        fun push(
            frame: T,
            encodedBytes: Int,
            mode: FramePacingMode,
            nowNs: Long
        ): PushResult<T> {
            jitter.observe(nowNs, cadenceNs)
            if (encodedBytes > 0) {
                val size = encodedBytes.toDouble()
                avgFrameBytes = if (avgFrameBytes == 0.0) {
                    size
                } else {
                    avgFrameBytes * (1.0 - FRAME_SIZE_EWMA_ALPHA) + size * FRAME_SIZE_EWMA_ALPHA
                }
            }
            when (mode) {
                FramePacingMode.LOWEST_LATENCY -> drift.reset()
                FramePacingMode.BALANCED -> drift.recordArrival()
            }
            val target = targetFrames(mode)
            val cap = when (mode) {
                FramePacingMode.LOWEST_LATENCY -> LOWEST_LATENCY_QUEUE_CAPACITY
                FramePacingMode.BALANCED -> (target + 2).coerceIn(4, PRESENT_QUEUE_CAPACITY)
            }
            val becameNonEmpty = queue.isEmpty()
            queue.add(QueuedFrame(frame, encodedBytes))
            var evicted: MutableList<T>? = null
            while (queue.size > cap) {
                val dropped = when (mode) {
                    FramePacingMode.LOWEST_LATENCY -> queue.removeAt(0).frame
                    FramePacingMode.BALANCED -> evictLowMotionOrOldest()
                } ?: break
                if (evicted == null) evicted = ArrayList(2)
                evicted.add(dropped)
            }
            return PushResult(
                evicted = evicted ?: emptyList(),
                becameNonEmpty = becameNonEmpty,
                depth = queue.size,
                targetFrames = target
            )
        }

        private fun evictLowMotionOrOldest(): T? {
            if (queue.size <= 1) return null
            // Never evict the newest frame (index size - 1). Among older candidates,
            // prefer the smallest frame below 0.7 * avgFrameBytes so trims hide inside
            // low-motion frames while preserving chronological order.
            val candidateEnd = queue.size - 1
            if (avgFrameBytes > 0.0) {
                val threshold = avgFrameBytes * LOW_MOTION_SIZE_RATIO
                var bestIdx = -1
                var bestBytes = Int.MAX_VALUE
                for (idx in 0 until candidateEnd) {
                    val bytes = queue[idx].encodedBytes
                    if (bytes > 0 && bytes.toDouble() < threshold && bytes < bestBytes) {
                        bestIdx = idx
                        bestBytes = bytes
                    }
                }
                if (bestIdx >= 0) {
                    return queue.removeAt(bestIdx).frame
                }
            }
            return queue.removeAt(0).frame
        }

        fun popForVsync(mode: FramePacingMode, nowNs: Long): PopResult<T> {
            val target = targetFrames(mode)
            if (queue.isEmpty()) {
                priming = true
                primeStartedNs = 0L
                excessVsyncs = 0
                drift.reset()
                return PopResult(
                    frame = null,
                    droppedItems = emptyList(),
                    hasMore = false,
                    remainingDepth = 0,
                    targetFrames = target
                )
            }
            return when (mode) {
                FramePacingMode.LOWEST_LATENCY -> {
                    priming = false
                    primeStartedNs = 0L
                    excessVsyncs = 0
                    drift.reset()
                    var dropped: MutableList<T>? = null
                    while (queue.size > LOWEST_LATENCY_QUEUE_CAPACITY) {
                        if (dropped == null) dropped = ArrayList(2)
                        dropped.add(queue.removeAt(0).frame)
                    }
                    val frame = queue.removeAt(0).frame
                    PopResult(
                        frame = frame,
                        droppedItems = dropped ?: emptyList(),
                        hasMore = queue.isNotEmpty(),
                        remainingDepth = queue.size,
                        targetFrames = 1
                    )
                }
                FramePacingMode.BALANCED -> {
                    val justPrimed = if (priming) {
                        if (primeStartedNs == 0L) {
                            primeStartedNs = nowNs
                        }
                        val waitedNs = (nowNs - primeStartedNs).coerceAtLeast(0L)
                        if (queue.size < target && waitedNs < BALANCED_MAX_PRIME_WAIT_NS) {
                            excessVsyncs = 0
                            return PopResult(
                                frame = null,
                                droppedItems = emptyList(),
                                hasMore = true,
                                remainingDepth = queue.size,
                                targetFrames = target
                            )
                        }
                        priming = false
                        primeStartedNs = 0L
                        drift.reset()
                        true
                    } else {
                        false
                    }

                    val driftTrim = if (justPrimed) {
                        false
                    } else {
                        drift.observeVsync(queue.size, target)
                    }

                    var dropped: MutableList<T>? = null
                    if (queue.size > target + 2) {
                        dropped = arrayListOf(queue.removeAt(0).frame)
                        excessVsyncs = 0
                        drift.onTrim()
                    } else if (queue.size > target + 1) {
                        excessVsyncs = (excessVsyncs + 1).coerceAtMost(255)
                        if (excessVsyncs >= BALANCED_TRIM_HYSTERESIS_VSYNCS || driftTrim) {
                            evictLowMotionOrOldest()?.let { evicted ->
                                dropped = arrayListOf(evicted)
                            }
                            excessVsyncs = 0
                            drift.onTrim()
                        }
                    } else {
                        excessVsyncs = 0
                        if (driftTrim && queue.size > target) {
                            evictLowMotionOrOldest()?.let { evicted ->
                                dropped = arrayListOf(evicted)
                                drift.onTrim()
                            }
                        }
                    }

                    val frame = queue.removeAt(0).frame
                    PopResult(
                        frame = frame,
                        droppedItems = dropped ?: emptyList(),
                        hasMore = queue.isNotEmpty(),
                        remainingDepth = queue.size,
                        targetFrames = target
                    )
                }
            }
        }

        fun drainAll(): List<T> {
            if (queue.isEmpty()) return emptyList()
            val all = ArrayList<T>(queue.size)
            for (item in queue) {
                all.add(item.frame)
            }
            queue.clear()
            priming = false
            primeStartedNs = 0L
            excessVsyncs = 0
            drift.reset()
            return all
        }

        fun clear() {
            queue.clear()
            jitter.reset()
            drift.reset()
            avgFrameBytes = 0.0
            priming = false
            primeStartedNs = 0L
            excessVsyncs = 0
        }

        fun hasPending(): Boolean = queue.isNotEmpty()

        fun size(): Int = queue.size

        fun avgFrameBytes(): Double = avgFrameBytes
    }

    internal class MonotonicPtsClock(
        private val nanoTimeProvider: () -> Long = System::nanoTime
    ) {
        private val lock = Any()
        private var lastPtsUs: Long = 0L

        fun nextPtsUs(): Long = synchronized(lock) {
            val candidate = (nanoTimeProvider() / 1_000L).coerceAtLeast(1L)
            val next = if (candidate > lastPtsUs) candidate else lastPtsUs + 1L
            lastPtsUs = next
            next
        }
    }

    internal class LatencySampleRing(capacity: Int = ROLLING_SAMPLE_CAPACITY) {
        private val cap = capacity.coerceAtLeast(1)
        private val samples = LongArray(cap)
        private val sortedScratch = LongArray(cap)
        private var len = 0
        private var next = 0

        fun push(valueUs: Long) {
            val clamped = valueUs.coerceAtLeast(0L)
            samples[next] = clamped
            next = (next + 1) % cap
            if (len < cap) {
                len++
            }
        }

        fun isEmpty(): Boolean = len == 0

        fun averageMs(): Double {
            if (len == 0) return 0.0
            var sum = 0L
            for (i in 0 until len) {
                sum += samples[i]
            }
            return (sum.toDouble() / len.toDouble()) / 1_000.0
        }

        fun p95Ms(): Double {
            if (len == 0) return 0.0
            System.arraycopy(samples, 0, sortedScratch, 0, len)
            Arrays.sort(sortedScratch, 0, len)
            val idx = (((len * 95) + 99) / 100 - 1).coerceIn(0, len - 1)
            return sortedScratch[idx].toDouble() / 1_000.0
        }

        fun maxMs(): Double {
            if (len == 0) return 0.0
            var maxVal = 0L
            for (i in 0 until len) {
                if (samples[i] > maxVal) {
                    maxVal = samples[i]
                }
            }
            return maxVal.toDouble() / 1_000.0
        }

        fun jitterMs(): Double {
            if (len < 2) return 0.0
            val start = if (len == cap) next else 0
            var diffSum = 0L
            var prev = samples[start]
            for (i in 1 until len) {
                val curr = samples[(start + i) % cap]
                diffSum += abs(curr - prev)
                prev = curr
            }
            return (diffSum.toDouble() / (len - 1).toDouble()) / 1_000.0
        }

        fun clear() {
            len = 0
            next = 0
        }
    }

    internal class VideoTelemetryTracker(capacity: Int = ROLLING_SAMPLE_CAPACITY) {
        private val lock = Any()
        private val queueRing = LatencySampleRing(capacity)
        private val decodeRing = LatencySampleRing(capacity)
        private val viewerRing = LatencySampleRing(capacity)
        private val presentIntervalRing = LatencySampleRing(capacity)
        private var lastPresentNs: Long = 0L
        private var consecutiveActiveFrames: Int = 0
        private val droppedQueue = AtomicLong(0L)
        private val droppedDecoder = AtomicLong(0L)
        private val droppedPacer = AtomicLong(0L)
        private val presentStutters = AtomicLong(0L)
        private val presentQueueDepth = AtomicInteger(0)
        private val jitterBufferTargetFrames = AtomicInteger(1)
        private val rfiRecoveryFrames = AtomicLong(0L)

        fun recordQueueWaitUs(waitUs: Long) = synchronized(lock) {
            queueRing.push(waitUs)
        }

        fun recordFrameDecoded(decodeUs: Long, viewerTotalUs: Long) = synchronized(lock) {
            decodeRing.push(decodeUs)
            viewerRing.push(viewerTotalUs)
        }

        fun recordPresentInterval(nowNs: Long, targetFps: Int) {
            var isStutter = false
            synchronized(lock) {
                val prev = lastPresentNs
                lastPresentNs = nowNs
                if (prev == 0L) {
                    consecutiveActiveFrames = 0
                    return
                }
                val dtNs = nowNs - prev
                if (dtNs <= 0L) {
                    consecutiveActiveFrames = 0
                    return
                }
                val dtUs = dtNs / 1_000L
                val fps = targetFps.coerceIn(1, MAX_TARGET_FPS).toLong()
                val nominalUs = 1_000_000L / fps
                val stutterThresholdUs = ((nominalUs * 7L) / 4L).coerceAtLeast(15_000L)
                // Damage-driven / VFR desktop capture (e.g. Wayland PipeWire on a mostly idle page)
                // emits infrequent wake-up frames (6-12 fps) that are normal idle cadence, not stutters.
                val idleGapUs = (nominalUs * 4L)
                    .coerceAtLeast(80_000L)
                    .coerceAtMost(PRESENT_IDLE_GAP_NS / 1_000L)
                if (dtUs > idleGapUs) {
                    consecutiveActiveFrames = 0
                    return
                }
                if (dtUs <= stutterThresholdUs) {
                    presentIntervalRing.push(dtUs)
                    consecutiveActiveFrames = (consecutiveActiveFrames + 1).coerceAtMost(1_000)
                } else {
                    if (consecutiveActiveFrames >= 2) {
                        presentIntervalRing.push(dtUs)
                        isStutter = true
                    }
                    consecutiveActiveFrames = 0
                }
            }
            if (isStutter) {
                presentStutters.incrementAndGet()
            }
        }

        fun recordPresentQueueState(depth: Int, targetFrames: Int) {
            presentQueueDepth.set(depth.coerceAtLeast(0))
            jitterBufferTargetFrames.set(targetFrames.coerceAtLeast(1))
        }

        fun recordRfiRecovery(count: Int = 1) {
            if (count > 0) {
                rfiRecoveryFrames.addAndGet(count.toLong())
            }
        }

        fun recordQueueDrop(count: Int) {
            if (count > 0) {
                droppedQueue.addAndGet(count.toLong())
            }
        }

        fun recordDecoderDrop(count: Int = 1) {
            if (count > 0) {
                droppedDecoder.addAndGet(count.toLong())
            }
        }

        fun recordPacerDrop(count: Int = 1) {
            if (count > 0) {
                droppedPacer.addAndGet(count.toLong())
            }
        }

        fun snapshot(): VideoTelemetrySnapshot = synchronized(lock) {
            VideoTelemetrySnapshot(
                decodeMs = decodeRing.averageMs(),
                decodeP95Ms = decodeRing.p95Ms(),
                queueMs = queueRing.averageMs(),
                queueP95Ms = queueRing.p95Ms(),
                viewerMs = viewerRing.averageMs(),
                viewerP95Ms = viewerRing.p95Ms(),
                viewerJitterMs = viewerRing.jitterMs(),
                droppedQueue = droppedQueue.get(),
                droppedDecoder = droppedDecoder.get(),
                droppedPacer = droppedPacer.get(),
                presentIntervalP95Ms = presentIntervalRing.p95Ms(),
                presentIntervalMaxMs = presentIntervalRing.maxMs(),
                presentStutters = presentStutters.get(),
                presentQueueDepth = presentQueueDepth.get(),
                jitterBufferTargetFrames = jitterBufferTargetFrames.get(),
                rfiRecoveryFrames = rfiRecoveryFrames.get()
            )
        }
    }

    internal class DecodeTimingTracker(maxEntries: Int = MAX_TRACKED_SUBMIT_TIMES) {
        private val cap = maxEntries.coerceAtLeast(1)
        private val lock = Any()
        private val ptsRing = LongArray(cap)
        private val submitNsRing = LongArray(cap)
        private val receivedNsRing = LongArray(cap)
        private val encodedBytesRing = IntArray(cap)
        private var head = 0
        private var count = 0

        fun recordSubmit(
            ptsUs: Long,
            nowNs: Long,
            receivedNs: Long = nowNs,
            encodedBytes: Int = 0
        ) = synchronized(lock) {
            if (count == cap) {
                // Overwrite oldest entry without allocating.
                ptsRing[head] = ptsUs
                submitNsRing[head] = nowNs
                receivedNsRing[head] = receivedNs
                encodedBytesRing[head] = encodedBytes
                head = (head + 1) % cap
            } else {
                val tail = (head + count) % cap
                ptsRing[tail] = ptsUs
                submitNsRing[tail] = nowNs
                receivedNsRing[tail] = receivedNs
                encodedBytesRing[tail] = encodedBytes
                count++
            }
        }

        fun complete(ptsUs: Long, nowNs: Long): Double? = synchronized(lock) {
            val slot = findSlotLocked(ptsUs) ?: return null
            val elapsedNs = (nowNs - submitNsRing[slot]).coerceAtLeast(0L)
            removeSlotLocked(slot)
            elapsedNs / 1_000_000.0
        }

        fun completeDetailed(ptsUs: Long, nowNs: Long, outDurationsUs: LongArray): Boolean = synchronized(lock) {
            val slot = findSlotLocked(ptsUs) ?: return false
            val decodeNs = (nowNs - submitNsRing[slot]).coerceAtLeast(0L)
            val receivedNs = receivedNsRing[slot]
            val viewerNs = (nowNs - receivedNs).coerceAtLeast(decodeNs)
            val encodedBytes = encodedBytesRing[slot]
            removeSlotLocked(slot)
            outDurationsUs[0] = decodeNs / 1_000L
            outDurationsUs[1] = viewerNs / 1_000L
            if (outDurationsUs.size >= 4) {
                outDurationsUs[2] = receivedNs
                outDurationsUs[3] = encodedBytes.toLong()
            }
            true
        }

        fun size(): Int = synchronized(lock) { count }

        fun clear() = synchronized(lock) {
            head = 0
            count = 0
        }

        private fun findSlotLocked(ptsUs: Long): Int? {
            for (i in 0 until count) {
                val idx = (head + i) % cap
                if (ptsRing[idx] == ptsUs) {
                    return idx
                }
            }
            return null
        }

        private fun removeSlotLocked(targetSlot: Int) {
            var pos = -1
            for (i in 0 until count) {
                if ((head + i) % cap == targetSlot) {
                    pos = i
                    break
                }
            }
            if (pos < 0) return
            if (pos == 0) {
                head = (head + 1) % cap
            } else {
                for (i in pos until count - 1) {
                    val dst = (head + i) % cap
                    val src = (head + i + 1) % cap
                    ptsRing[dst] = ptsRing[src]
                    submitNsRing[dst] = submitNsRing[src]
                    receivedNsRing[dst] = receivedNsRing[src]
                    encodedBytesRing[dst] = encodedBytesRing[src]
                }
            }
            count--
        }
    }

    internal data class ConfigAttemptResult<T>(
        val value: T,
        val usedFallback: Boolean,
        val tier: Int = if (usedFallback) 2 else 0
    )

    internal data class DecoderCandidate(
        val name: String,
        val supportedTypes: List<String>,
        val isHardwareAccelerated: Boolean,
        val isSoftwareOnly: Boolean
    )

    companion object {
        private const val TAG = "VideoDecoder"
        const val CODEC_H264 = 0
        const val CODEC_HEVC = 1
        const val CODEC_AV1 = 2

        const val CODEC_BIT_H264 = 1
        const val CODEC_BIT_HEVC = 2
        const val CODEC_BIT_AV1 = 4

        const val MIME_H264 = MediaFormat.MIMETYPE_VIDEO_AVC
        const val MIME_HEVC = MediaFormat.MIMETYPE_VIDEO_HEVC
        const val MIME_AV1 = MediaFormat.MIMETYPE_VIDEO_AV1

        internal const val KEY_LOW_LATENCY_NAME = "low-latency"
        internal const val KEY_PRIORITY_NAME = "priority"
        internal const val KEY_OPERATING_RATE_NAME = "operating-rate"
        internal const val KEY_VENDOR_QTI_LOW_LATENCY = "vendor.qti-ext-dec-low-latency.enable"
        internal const val KEY_VENDOR_RTC_LOW_LATENCY = "vendor.rtc-ext-dec-low-latency.enable"
        internal const val KEY_VENDOR_GENERIC_LOW_LATENCY = "vendor.low-latency.enable"
        internal const val KEY_CROP_LEFT = "crop-left"
        internal const val KEY_CROP_TOP = "crop-top"
        internal const val KEY_CROP_RIGHT = "crop-right"
        internal const val KEY_CROP_BOTTOM = "crop-bottom"

        internal const val DEFAULT_TARGET_FPS = 60
        internal const val INPUT_QUEUE_CAPACITY = 12
        internal const val BALANCED_MAX_BACKLOG = 2
        internal const val PRESENT_QUEUE_CAPACITY = 6
        internal const val LOWEST_LATENCY_QUEUE_CAPACITY = 2
        internal const val BALANCED_MIN_TARGET_FRAMES = 1
        internal const val MAX_TARGET_FPS = 360
        internal const val BALANCED_MAX_TARGET_FRAMES = 4
        internal const val BALANCED_MAX_PRIME_WAIT_NS = 36_000_000L
        internal const val BALANCED_TRIM_HYSTERESIS_VSYNCS = 6
        internal const val LOW_MOTION_SIZE_RATIO = 0.7
        internal const val FRAME_SIZE_EWMA_ALPHA = 0.05
        internal const val DRIFT_DEPTH_EWMA_ALPHA = 0.05
        internal const val DRIFT_IMBALANCE_EWMA_ALPHA = 0.02
        internal const val DRIFT_TRIM_EXCESS_THRESHOLD = 0.85
        internal const val DRIFT_TRIM_HYSTERESIS_VSYNCS = 12
        internal const val STEADY_SURPLUS_TRIM_VSYNCS = 26
        internal const val JITTER_RING_CAPACITY = 256
        internal const val ARRIVAL_IDLE_RESET_NS = 120_000_000L
        internal const val PRESENT_IDLE_GAP_NS = 250_000_000L
        internal const val MAX_TRACKED_SUBMIT_TIMES = 64
        internal const val ROLLING_SAMPLE_CAPACITY = 128

        private const val INPUT_TIMEOUT_US = 8_000L
        private const val OUTPUT_POLL_TIMEOUT_US = 5_000L
        private const val PRESENT_MIN_WAIT_NS = 8_000_000L
        private const val SHUTDOWN_JOIN_TIMEOUT_MS = 300L

        private val SOFTWARE_CODEC_PREFIXES = listOf(
            "c2.android.",
            "omx.google.",
            "omx.ffmpeg.",
            "c2.vpx."
        )

        internal fun resolveOutputFormatDimensions(
            formatWidth: Int,
            formatHeight: Int,
            cropLeft: Int? = null,
            cropTop: Int? = null,
            cropRight: Int? = null,
            cropBottom: Int? = null
        ): Pair<Int, Int>? {
            val hasCrop = cropLeft != null &&
                cropTop != null &&
                cropRight != null &&
                cropBottom != null &&
                cropRight >= cropLeft &&
                cropBottom >= cropTop
            val width = if (hasCrop) cropRight!! - cropLeft!! + 1 else formatWidth
            val height = if (hasCrop) cropBottom!! - cropTop!! + 1 else formatHeight
            return if (width > 0 && height > 0) width to height else null
        }

        internal fun extractOutputFormatDimensions(format: MediaFormat): Pair<Int, Int>? {
            val formatW = if (format.containsKey(MediaFormat.KEY_WIDTH)) {
                format.getInteger(MediaFormat.KEY_WIDTH)
            } else {
                0
            }
            val formatH = if (format.containsKey(MediaFormat.KEY_HEIGHT)) {
                format.getInteger(MediaFormat.KEY_HEIGHT)
            } else {
                0
            }
            val cropLeft = if (format.containsKey(KEY_CROP_LEFT)) format.getInteger(KEY_CROP_LEFT) else null
            val cropTop = if (format.containsKey(KEY_CROP_TOP)) format.getInteger(KEY_CROP_TOP) else null
            val cropRight = if (format.containsKey(KEY_CROP_RIGHT)) format.getInteger(KEY_CROP_RIGHT) else null
            val cropBottom = if (format.containsKey(KEY_CROP_BOTTOM)) format.getInteger(KEY_CROP_BOTTOM) else null
            return resolveOutputFormatDimensions(
                formatWidth = formatW,
                formatHeight = formatH,
                cropLeft = cropLeft,
                cropTop = cropTop,
                cropRight = cropRight,
                cropBottom = cropBottom
            )
        }

        fun probeSupportedCodecsMask(): Int = probeSupportedCodecsMask(listDecoderCandidates())

        internal fun buildLowLatencyIntegerKeys(
            apiLevel: Int,
            includeVendorAndOperatingRate: Boolean
        ): Map<String, Int> = buildLowLatencyIntegerKeys(
            apiLevel = apiLevel,
            includeOperatingRate = includeVendorAndOperatingRate,
            includeVendorKeys = includeVendorAndOperatingRate
        )

        internal fun buildLowLatencyIntegerKeys(
            apiLevel: Int,
            includeOperatingRate: Boolean,
            includeVendorKeys: Boolean
        ): Map<String, Int> {
            val keys = LinkedHashMap<String, Int>()
            if (apiLevel >= Build.VERSION_CODES.R) {
                keys[KEY_LOW_LATENCY_NAME] = 1
            }
            keys[KEY_PRIORITY_NAME] = 0
            if (includeOperatingRate) {
                keys[KEY_OPERATING_RATE_NAME] = Short.MAX_VALUE.toInt()
            }
            if (includeVendorKeys) {
                keys[KEY_VENDOR_QTI_LOW_LATENCY] = 1
                keys[KEY_VENDOR_RTC_LOW_LATENCY] = 1
                keys[KEY_VENDOR_GENERIC_LOW_LATENCY] = 1
            }
            return keys
        }

        internal fun <T> configureWithLowLatencyFallback(
            configureLowLatency: () -> T,
            configureFallback: () -> T,
            onLowLatencyFailure: (Exception) -> Unit = {}
        ): ConfigAttemptResult<T> {
            return try {
                ConfigAttemptResult(value = configureLowLatency(), usedFallback = false, tier = 0)
            } catch (e: Exception) {
                onLowLatencyFailure(e)
                ConfigAttemptResult(value = configureFallback(), usedFallback = true, tier = 2)
            }
        }

        internal fun <T> configureWithTieredFallback(
            configureFullLowLatency: () -> T,
            configureOperatingRateOnly: () -> T,
            configureStandardFallback: () -> T,
            onTierFailure: (tier: Int, error: Exception) -> Unit = { _, _ -> }
        ): ConfigAttemptResult<T> {
            return try {
                ConfigAttemptResult(value = configureFullLowLatency(), usedFallback = false, tier = 0)
            } catch (e: Exception) {
                onTierFailure(0, e)
                try {
                    ConfigAttemptResult(value = configureOperatingRateOnly(), usedFallback = true, tier = 1)
                } catch (e2: Exception) {
                    onTierFailure(1, e2)
                    ConfigAttemptResult(value = configureStandardFallback(), usedFallback = true, tier = 2)
                }
            }
        }

        internal fun selectRenderDecisions(
            readyCount: Int,
            mode: FramePacingMode
        ): List<Boolean> {
            if (readyCount <= 0) return emptyList()
            return when (mode) {
                FramePacingMode.LOWEST_LATENCY -> {
                    List(readyCount) { index -> index == readyCount - 1 }
                }
                FramePacingMode.BALANCED -> {
                    val dropCount = (readyCount - BALANCED_MAX_BACKLOG).coerceAtLeast(0)
                    List(readyCount) { index -> index >= dropCount }
                }
            }
        }

        internal fun mimeForCodec(codecType: Int): String = when (codecType) {
            CODEC_AV1 -> MIME_AV1
            CODEC_HEVC -> MIME_HEVC
            else -> MIME_H264
        }

        internal fun codecBitForMime(mime: String): Int = when {
            mime.equals(MIME_H264, ignoreCase = true) -> CODEC_BIT_H264
            mime.equals(MIME_HEVC, ignoreCase = true) -> CODEC_BIT_HEVC
            mime.equals(MIME_AV1, ignoreCase = true) -> CODEC_BIT_AV1
            else -> 0
        }

        internal fun isKnownSoftwareCodecName(name: String): Boolean {
            val lower = name.lowercase()
            return SOFTWARE_CODEC_PREFIXES.any { lower.startsWith(it) }
        }

        internal fun probeSupportedCodecsMask(candidates: List<DecoderCandidate>): Int {
            var mask = 0
            for (candidate in candidates) {
                if (!candidate.isHardwareAccelerated || candidate.isSoftwareOnly) continue
                if (isKnownSoftwareCodecName(candidate.name)) continue
                for (mime in candidate.supportedTypes) {
                    mask = mask or codecBitForMime(mime)
                }
            }
            return mask
        }

        internal fun selectPreferredDecoderName(
            mime: String,
            candidates: List<DecoderCandidate>
        ): String? {
            val hardwareMatches = candidates.filter { candidate ->
                candidate.isHardwareAccelerated &&
                    !candidate.isSoftwareOnly &&
                    !isKnownSoftwareCodecName(candidate.name) &&
                    candidate.supportedTypes.any { it.equals(mime, ignoreCase = true) }
            }
            return hardwareMatches.firstOrNull {
                it.name.contains(".low_latency", ignoreCase = true)
            }?.name ?: hardwareMatches.firstOrNull()?.name
        }

        private fun listDecoderCandidates(): List<DecoderCandidate> {
            val infos = runCatching {
                MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            }.getOrNull() ?: return emptyList()

            return infos.mapNotNull { info ->
                if (info.isEncoder) return@mapNotNull null
                val isSoftwareOnly = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isSoftwareOnly
                } else {
                    isKnownSoftwareCodecName(info.name)
                }
                val isHardware = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated && !isSoftwareOnly
                } else {
                    !isSoftwareOnly
                }
                DecoderCandidate(
                    name = info.name,
                    supportedTypes = info.supportedTypes.toList(),
                    isHardwareAccelerated = isHardware,
                    isSoftwareOnly = isSoftwareOnly
                )
            }
        }
    }
}
