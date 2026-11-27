package com.remoters.android.video

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.util.ArrayDeque
import java.util.Arrays
import java.util.LinkedHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlin.math.abs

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
        val droppedPacer: Long = 0L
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
                newPipeline = DecoderPipeline(newSurface)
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
        hdr: Boolean = requestedHdr
    ) {
        if (width <= 0 || height <= 0 || data.isEmpty()) return

        val nowNs = System.nanoTime()
        val pipeline: DecoderPipeline?
        val frameCopy = data.copyOf()
        val frame = EncodedFrame(
            codecType = codecType,
            keyframe = keyframe,
            width = width,
            height = height,
            hdr = hdr,
            data = frameCopy,
            receivedNs = nowNs
        )

        synchronized(stateLock) {
            if (released) return
            if (keyframe) {
                pendingKeyframe = frame.copyWithClonedData()
            }
            val activeSurface = surface
            pipeline = if (activeSurface != null && activeSurface.isValid) activePipeline else null
        }

        // Non-blocking enqueue so MediaCodec never stalls the Rust QUIC/JNI thread.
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

    private inner class DecoderPipeline(private val targetSurface: Surface) {
        private val inputQueue = FrameInputQueue(INPUT_QUEUE_CAPACITY)
        private val ptsClock = MonotonicPtsClock()
        private val timingTracker = DecodeTimingTracker(MAX_TRACKED_SUBMIT_TIMES)
        private val stopping = AtomicBoolean(false)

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
        private var inputThread: Thread? = null

        fun start() {
            val thread = Thread({ runInputLoop() }, "VideoDecodeInput").apply {
                isDaemon = true
                priority = Thread.MAX_PRIORITY - 1
            }
            inputThread = thread
            thread.start()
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

            if (awaitingKeyframe && !frame.keyframe) {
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
                timingTracker.recordSubmit(ptsUs, submitNs, receivedNs)
                val flags = if (frame.keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                activeCodec.queueInputBuffer(inputIndex, 0, frame.data.size, ptsUs, flags)
                if (frame.keyframe) {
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
                val attempt = configureWithLowLatencyFallback(
                    configureLowLatency = {
                        createAndStartCodec(
                            mime = mime,
                            width = width,
                            height = height,
                            hdr = hdr,
                            includeVendorAndOperatingRate = true
                        )
                    },
                    configureFallback = {
                        createAndStartCodec(
                            mime = mime,
                            width = width,
                            height = height,
                            hdr = hdr,
                            includeVendorAndOperatingRate = false
                        )
                    },
                    onLowLatencyFailure = { error ->
                        Log.w(
                            TAG,
                            "Low-latency vendor/operating-rate MediaCodec config rejected for $mime ${width}x$height, retrying standard config",
                            error
                        )
                    }
                )
                val instance = attempt.value
                codec = instance
                currentCodecType = codecType
                currentWidth = width
                currentHeight = height
                currentHdr = hdr
                awaitingKeyframe = false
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
            includeVendorAndOperatingRate: Boolean
        ): MediaCodec {
            val format = buildMediaFormat(
                mime = mime,
                width = width,
                height = height,
                hdr = hdr,
                includeVendorAndOperatingRate = includeVendorAndOperatingRate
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

        private fun runOutputLoop(activeCodec: MediaCodec, running: AtomicBoolean) {
            val info = MediaCodec.BufferInfo()
            val readyBuffers = ArrayList<ReadyOutputBuffer>(4)
            val durationsUs = LongArray(2)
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
                    readyBuffers.add(ReadyOutputBuffer(firstIndex, info.size, info.presentationTimeUs))

                    // Drain any additional immediately-ready frames so frame pacing can drop stale ones.
                    while (running.get() && !stopping.get()) {
                        val nextIndex = activeCodec.dequeueOutputBuffer(info, 0L)
                        if (nextIndex >= 0) {
                            readyBuffers.add(
                                ReadyOutputBuffer(nextIndex, info.size, info.presentationTimeUs)
                            )
                        } else if (nextIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            notifyOutputFormat(activeCodec)
                        } else {
                            break
                        }
                    }

                    val decisions = selectRenderDecisions(readyBuffers.size, framePacingMode)
                    for (i in readyBuffers.indices) {
                        val buf = readyBuffers[i]
                        val render = decisions[i] && buf.size > 0
                        val hasTiming = timingTracker.completeDetailed(
                            buf.ptsUs,
                            System.nanoTime(),
                            durationsUs
                        )
                        activeCodec.releaseOutputBuffer(buf.index, render)
                        if (render && hasTiming) {
                            val decodeUs = durationsUs[0]
                            val viewerTotalUs = durationsUs[1]
                            recordDecodeLatencyMs(decodeUs / 1_000.0)
                            telemetryTracker.recordFrameDecoded(
                                decodeUs = decodeUs,
                                viewerTotalUs = viewerTotalUs
                            )
                        } else if (!render && buf.size > 0) {
                            telemetryTracker.recordPacerDrop()
                        }
                    }
                } catch (e: Exception) {
                    if (running.get() && !stopping.get()) {
                        Log.w(TAG, "MediaCodec output drain error", e)
                    }
                    break
                }
            }
        }

        private fun notifyOutputFormat(activeCodec: MediaCodec) {
            val outputFormat = runCatching { activeCodec.outputFormat }.getOrNull() ?: return
            val dims = extractOutputFormatDimensions(outputFormat) ?: return
            onOutputFormatChanged?.invoke(dims.first, dims.second)
        }

        private fun releaseCodec() {
            stopOutputThread()
            timingTracker.clear()
            val existing = codec
            codec = null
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
        includeVendorAndOperatingRate: Boolean
    ): MediaFormat {
        return MediaFormat.createVideoFormat(mime, width, height).apply {
            val integerKeys = buildLowLatencyIntegerKeys(
                apiLevel = Build.VERSION.SDK_INT,
                includeVendorAndOperatingRate = includeVendorAndOperatingRate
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
        val receivedNs: Long = 0L
    ) {
        fun copyWithClonedData(): EncodedFrame = copy(data = data.copyOf())
    }

    private data class ReadyOutputBuffer(
        val index: Int,
        val size: Int,
        val ptsUs: Long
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
                    // Preserve a pending keyframe at head so decoder startup is not corrupted.
                    if (deque.peekFirst()?.keyframe == true) {
                        dropped = 1
                        return@withLock dropped
                    }
                    deque.removeFirst()
                    dropped = 1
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
        private val droppedQueue = AtomicLong(0L)
        private val droppedDecoder = AtomicLong(0L)
        private val droppedPacer = AtomicLong(0L)

        fun recordQueueWaitUs(waitUs: Long) = synchronized(lock) {
            queueRing.push(waitUs)
        }

        fun recordFrameDecoded(decodeUs: Long, viewerTotalUs: Long) = synchronized(lock) {
            decodeRing.push(decodeUs)
            viewerRing.push(viewerTotalUs)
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
                droppedPacer = droppedPacer.get()
            )
        }
    }

    internal class DecodeTimingTracker(maxEntries: Int = MAX_TRACKED_SUBMIT_TIMES) {
        private val cap = maxEntries.coerceAtLeast(1)
        private val lock = Any()
        private val ptsRing = LongArray(cap)
        private val submitNsRing = LongArray(cap)
        private val receivedNsRing = LongArray(cap)
        private var head = 0
        private var count = 0

        fun recordSubmit(ptsUs: Long, nowNs: Long, receivedNs: Long = nowNs) = synchronized(lock) {
            if (count == cap) {
                // Overwrite oldest entry without allocating.
                ptsRing[head] = ptsUs
                submitNsRing[head] = nowNs
                receivedNsRing[head] = receivedNs
                head = (head + 1) % cap
            } else {
                val tail = (head + count) % cap
                ptsRing[tail] = ptsUs
                submitNsRing[tail] = nowNs
                receivedNsRing[tail] = receivedNs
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
            val viewerNs = (nowNs - receivedNsRing[slot]).coerceAtLeast(decodeNs)
            removeSlotLocked(slot)
            outDurationsUs[0] = decodeNs / 1_000L
            outDurationsUs[1] = viewerNs / 1_000L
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
                }
            }
            count--
        }
    }

    internal data class ConfigAttemptResult<T>(
        val value: T,
        val usedFallback: Boolean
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

        internal const val INPUT_QUEUE_CAPACITY = 2
        internal const val BALANCED_MAX_BACKLOG = 2
        internal const val MAX_TRACKED_SUBMIT_TIMES = 64
        internal const val ROLLING_SAMPLE_CAPACITY = 128

        private const val INPUT_TIMEOUT_US = 8_000L
        private const val OUTPUT_POLL_TIMEOUT_US = 5_000L
        private const val SHUTDOWN_JOIN_TIMEOUT_MS = 300L

        private val SOFTWARE_CODEC_PREFIXES = listOf(
            "c2.android.",
            "omx.google.",
            "omx.ffmpeg.",
            "c2.vpx."
        )

        fun probeSupportedCodecsMask(): Int = probeSupportedCodecsMask(listDecoderCandidates())

        internal fun buildLowLatencyIntegerKeys(
            apiLevel: Int,
            includeVendorAndOperatingRate: Boolean
        ): Map<String, Int> {
            val keys = LinkedHashMap<String, Int>()
            if (apiLevel >= Build.VERSION_CODES.R) {
                keys[KEY_LOW_LATENCY_NAME] = 1
            }
            keys[KEY_PRIORITY_NAME] = 0
            if (includeVendorAndOperatingRate) {
                keys[KEY_OPERATING_RATE_NAME] = Short.MAX_VALUE.toInt()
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
                ConfigAttemptResult(value = configureLowLatency(), usedFallback = false)
            } catch (e: Exception) {
                onLowLatencyFailure(e)
                ConfigAttemptResult(value = configureFallback(), usedFallback = true)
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
