package com.remoters.android.video

import com.remoters.android.ui.JsonParsers
import com.remoters.android.ui.StreamStats
import com.remoters.android.ui.session.formatFrameDrops
import com.remoters.android.ui.session.formatLatencyWithP95
import com.remoters.android.ui.session.formatPresentPacing
import com.remoters.android.ui.session.formatQueueJitter
import com.remoters.android.ui.session.formatTransportTelemetry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VideoDecoderTest {

    @Test
    fun codecConstantsAndMimeMappingsMatchProtocol() {
        assertEquals(0, VideoDecoder.CODEC_H264)
        assertEquals(1, VideoDecoder.CODEC_HEVC)
        assertEquals(2, VideoDecoder.CODEC_AV1)

        assertEquals(1, VideoDecoder.CODEC_BIT_H264)
        assertEquals(2, VideoDecoder.CODEC_BIT_HEVC)
        assertEquals(4, VideoDecoder.CODEC_BIT_AV1)

        assertEquals("video/avc", VideoDecoder.MIME_H264)
        assertEquals("video/hevc", VideoDecoder.MIME_HEVC)
        assertEquals("video/av01", VideoDecoder.MIME_AV1)

        assertEquals(VideoDecoder.MIME_H264, VideoDecoder.mimeForCodec(VideoDecoder.CODEC_H264))
        assertEquals(VideoDecoder.MIME_HEVC, VideoDecoder.mimeForCodec(VideoDecoder.CODEC_HEVC))
        assertEquals(VideoDecoder.MIME_AV1, VideoDecoder.mimeForCodec(VideoDecoder.CODEC_AV1))

        assertEquals(VideoDecoder.CODEC_BIT_H264, VideoDecoder.codecBitForMime("video/avc"))
        assertEquals(VideoDecoder.CODEC_BIT_HEVC, VideoDecoder.codecBitForMime("video/hevc"))
        assertEquals(VideoDecoder.CODEC_BIT_AV1, VideoDecoder.codecBitForMime("video/av01"))
        assertEquals(0, VideoDecoder.codecBitForMime("video/x-vnd.on2.vp8"))
    }

    @Test
    fun probesHardwareCodecBitmaskAndExcludesSoftwareDecoders() {
        val xiaomi17Candidates = listOf(
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.avc.decoder.low_latency",
                supportedTypes = listOf("video/avc"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.hevc.decoder.low_latency",
                supportedTypes = listOf("video/hevc"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.av1.decoder.low_latency",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.android.av1.decoder",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = false,
                isSoftwareOnly = true
            )
        )

        val fullMask = VideoDecoder.probeSupportedCodecsMask(xiaomi17Candidates)
        assertEquals(
            VideoDecoder.CODEC_BIT_H264 or VideoDecoder.CODEC_BIT_HEVC or VideoDecoder.CODEC_BIT_AV1,
            fullMask
        )

        val softwareAv1Only = listOf(
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.avc.decoder",
                supportedTypes = listOf("video/avc"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.android.av1.decoder",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            )
        )
        assertEquals(
            VideoDecoder.CODEC_BIT_H264,
            VideoDecoder.probeSupportedCodecsMask(softwareAv1Only)
        )
    }

    @Test
    fun prefersHardwareLowLatencyDecoderAndIgnoresSoftwareDecoders() {
        val candidates = listOf(
            VideoDecoder.DecoderCandidate(
                name = "c2.android.av1.decoder",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = false,
                isSoftwareOnly = true
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.av1.decoder",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            ),
            VideoDecoder.DecoderCandidate(
                name = "c2.qti.av1.decoder.low_latency",
                supportedTypes = listOf("video/av01"),
                isHardwareAccelerated = true,
                isSoftwareOnly = false
            )
        )

        assertEquals(
            "c2.qti.av1.decoder.low_latency",
            VideoDecoder.selectPreferredDecoderName("video/av01", candidates)
        )
        assertNull(VideoDecoder.selectPreferredDecoderName("video/hevc", candidates))
    }

    @Test
    fun parsesAv1AndHdrFromStatsJson() {
        val hdrStats = JsonParsers.parseStats(
            """{"ok":true,"width":2400,"height":1080,"targetFps":120,"codec":"AV1","hdr":true,"fps":119.5,"videoBps":45000000.0,"rttMs":2.4,"encodeMs":1.8,"e2eMs":7.1,"lostPackets":0}"""
        )
        assertNotNull(hdrStats)
        assertEquals("AV1", hdrStats!!.codec)
        assertTrue(hdrStats.hdr)
        assertEquals(2400, hdrStats.width)

        val sdrStats = JsonParsers.parseStats(
            """{"ok":true,"width":1920,"height":1080,"targetFps":60,"codec":"H.264","fps":60.0,"videoBps":12000000.0,"rttMs":4.0,"encodeMs":2.0,"e2eMs":8.0,"lostPackets":0}"""
        )
        assertNotNull(sdrStats)
        assertEquals("H.264", sdrStats!!.codec)
        assertFalse(sdrStats.hdr)
    }

    @Test
    fun frameInputQueueFlushesStaleFramesOnKeyframeAndCapsBacklog() {
        val queue = VideoDecoder.FrameInputQueue(capacity = 2)
        fun frame(id: Byte, keyframe: Boolean) = VideoDecoder.EncodedFrame(
            codecType = VideoDecoder.CODEC_H264,
            keyframe = keyframe,
            width = 1920,
            height = 1080,
            hdr = false,
            data = byteArrayOf(id)
        )

        // Fill with 2 P-frames; a 3rd P-frame evicts the oldest P-frame.
        assertEquals(0, queue.enqueue(frame(1, keyframe = false)))
        assertEquals(0, queue.enqueue(frame(2, keyframe = false)))
        assertEquals(1, queue.enqueue(frame(3, keyframe = false)))
        assertEquals(2, queue.size())

        // Keyframe arrival immediately flushes both obsolete queued P-frames.
        assertEquals(2, queue.enqueue(frame(4, keyframe = true)))
        assertEquals(1, queue.size())
        val kf = queue.pollNow()
        assertNotNull(kf)
        assertTrue(kf!!.keyframe)
        assertEquals(4.toByte(), kf.data[0])
        assertNull(queue.pollNow())

        // Pending keyframe at head is preserved when P-frames overflow capacity.
        assertEquals(0, queue.enqueue(frame(10, keyframe = true)))
        assertEquals(0, queue.enqueue(frame(11, keyframe = false)))
        assertEquals(1, queue.enqueue(frame(12, keyframe = false)))
        assertEquals(10.toByte(), queue.pollNow()!!.data[0])
        assertEquals(11.toByte(), queue.pollNow()!!.data[0])
        assertNull(queue.pollNow())
    }

    @Test
    fun monotonicPtsClockIsStrictlyIncreasingAcrossHighRefreshAndClockStalls() {
        val timestampsNs = longArrayOf(
            10_000_000L, // 10_000 us
            18_333_000L, // ~120Hz (+8.333ms)
            18_333_000L, // same timestamp -> must bump +1us
            15_000_000L, // backwards clock -> must still bump +1us
            26_666_000L  // next 120Hz tick
        )
        var idx = 0
        val clock = VideoDecoder.MonotonicPtsClock { timestampsNs[idx++] }

        val p0 = clock.nextPtsUs()
        val p1 = clock.nextPtsUs()
        val p2 = clock.nextPtsUs()
        val p3 = clock.nextPtsUs()
        val p4 = clock.nextPtsUs()

        assertEquals(10_000L, p0)
        assertEquals(18_333L, p1)
        assertEquals(18_334L, p2)
        assertEquals(18_335L, p3)
        assertEquals(26_666L, p4)
    }

    @Test
    fun decodeTimingTrackerCapsEntriesAndPreventsLeaksOnDroppedFrames() {
        val tracker = VideoDecoder.DecodeTimingTracker(maxEntries = 4)
        for (i in 1L..10L) {
            tracker.recordSubmit(ptsUs = i * 1_000L, nowNs = i * 1_000_000L)
        }
        assertEquals(4, tracker.size())
        // Earliest entries (1..6) were pruned.
        assertNull(tracker.complete(ptsUs = 1_000L, nowNs = 20_000_000L))
        assertNull(tracker.complete(ptsUs = 6_000L, nowNs = 20_000_000L))
        // Recent entry (10) is retained and computes accurate decode duration.
        val elapsedMs = tracker.complete(ptsUs = 10_000L, nowNs = 12_500_000L)
        assertNotNull(elapsedMs)
        assertEquals(2.5, elapsedMs!!, 0.001)
        assertEquals(3, tracker.size())
    }

    @Test
    fun vendorLowLatencyKeysAndFallbackHelperBehaveCorrectly() {
        val fullKeysApi30 = VideoDecoder.buildLowLatencyIntegerKeys(
            apiLevel = 30,
            includeVendorAndOperatingRate = true
        )
        assertEquals(1, fullKeysApi30[VideoDecoder.KEY_LOW_LATENCY_NAME])
        assertEquals(0, fullKeysApi30[VideoDecoder.KEY_PRIORITY_NAME])
        assertEquals(Short.MAX_VALUE.toInt(), fullKeysApi30[VideoDecoder.KEY_OPERATING_RATE_NAME])
        assertEquals(1, fullKeysApi30[VideoDecoder.KEY_VENDOR_QTI_LOW_LATENCY])
        assertEquals(1, fullKeysApi30[VideoDecoder.KEY_VENDOR_RTC_LOW_LATENCY])
        assertEquals(1, fullKeysApi30[VideoDecoder.KEY_VENDOR_GENERIC_LOW_LATENCY])

        val fallbackKeysApi30 = VideoDecoder.buildLowLatencyIntegerKeys(
            apiLevel = 30,
            includeVendorAndOperatingRate = false
        )
        assertEquals(1, fallbackKeysApi30[VideoDecoder.KEY_LOW_LATENCY_NAME])
        assertEquals(0, fallbackKeysApi30[VideoDecoder.KEY_PRIORITY_NAME])
        assertFalse(fallbackKeysApi30.containsKey(VideoDecoder.KEY_OPERATING_RATE_NAME))
        assertFalse(fallbackKeysApi30.containsKey(VideoDecoder.KEY_VENDOR_QTI_LOW_LATENCY))
        assertFalse(fallbackKeysApi30.containsKey(VideoDecoder.KEY_VENDOR_RTC_LOW_LATENCY))
        assertFalse(fallbackKeysApi30.containsKey(VideoDecoder.KEY_VENDOR_GENERIC_LOW_LATENCY))

        val keysApi29 = VideoDecoder.buildLowLatencyIntegerKeys(
            apiLevel = 29,
            includeVendorAndOperatingRate = true
        )
        assertFalse(keysApi29.containsKey(VideoDecoder.KEY_LOW_LATENCY_NAME))
        assertEquals(0, keysApi29[VideoDecoder.KEY_PRIORITY_NAME])

        // Succeeds on low-latency attempt without calling fallback.
        var fallbackCalls = 0
        val primary = VideoDecoder.configureWithLowLatencyFallback(
            configureLowLatency = { "low-latency-codec" },
            configureFallback = {
                fallbackCalls++
                "fallback-codec"
            }
        )
        assertEquals("low-latency-codec", primary.value)
        assertFalse(primary.usedFallback)
        assertEquals(0, fallbackCalls)

        // Falls back cleanly when vendor/operating-rate configure throws.
        var capturedError: Exception? = null
        val recovered = VideoDecoder.configureWithLowLatencyFallback(
            configureLowLatency = { throw IllegalArgumentException("vendor key rejected") },
            configureFallback = { "standard-codec" },
            onLowLatencyFailure = { capturedError = it }
        )
        assertEquals("standard-codec", recovered.value)
        assertTrue(recovered.usedFallback)
        assertNotNull(capturedError)
    }

    @Test
    fun framePacingDecisionsDropStaleBuffersInLowestLatencyAndKeepSteadilyInBalanced() {
        assertEquals(
            emptyList<Boolean>(),
            VideoDecoder.selectRenderDecisions(0, VideoDecoder.FramePacingMode.LOWEST_LATENCY)
        )
        assertEquals(
            listOf(true),
            VideoDecoder.selectRenderDecisions(1, VideoDecoder.FramePacingMode.LOWEST_LATENCY)
        )
        assertEquals(
            listOf(false, false, true),
            VideoDecoder.selectRenderDecisions(3, VideoDecoder.FramePacingMode.LOWEST_LATENCY)
        )

        assertEquals(
            listOf(true),
            VideoDecoder.selectRenderDecisions(1, VideoDecoder.FramePacingMode.BALANCED)
        )
        assertEquals(
            listOf(true, true),
            VideoDecoder.selectRenderDecisions(2, VideoDecoder.FramePacingMode.BALANCED)
        )
        assertEquals(
            listOf(false, false, true, true),
            VideoDecoder.selectRenderDecisions(4, VideoDecoder.FramePacingMode.BALANCED)
        )

        val decoder = VideoDecoder()
        assertEquals(VideoDecoder.FramePacingMode.LOWEST_LATENCY, decoder.framePacingMode)
        decoder.setFramePacingMode(VideoDecoder.FramePacingMode.BALANCED)
        assertEquals(VideoDecoder.FramePacingMode.BALANCED, decoder.framePacingMode)
        decoder.release()
    }

    @Test
    fun resolvesOutputFormatDimensionsUsingCropRectWhenPresent() {
        // Macroblock-padded 1920x1088 with crop rect -> exact 1920x1080
        assertEquals(
            1920 to 1080,
            VideoDecoder.resolveOutputFormatDimensions(
                formatWidth = 1920,
                formatHeight = 1088,
                cropLeft = 0,
                cropTop = 0,
                cropRight = 1919,
                cropBottom = 1079
            )
        )
        // Non-16:9 padded 2656x1232 with crop rect -> exact 2656x1220
        assertEquals(
            2656 to 1220,
            VideoDecoder.resolveOutputFormatDimensions(
                formatWidth = 2656,
                formatHeight = 1232,
                cropLeft = 0,
                cropTop = 0,
                cropRight = 2655,
                cropBottom = 1219
            )
        )
        // No crop keys -> raw format dimensions (e.g. 4K)
        assertEquals(
            3840 to 2160,
            VideoDecoder.resolveOutputFormatDimensions(3840, 2160)
        )
        // Invalid dimensions return null
        assertNull(VideoDecoder.resolveOutputFormatDimensions(0, 0))
    }

    @Test
    fun latencySampleRingAndVideoTelemetryTrackerComputeP95JitterAndDrops() {
        val ring = VideoDecoder.LatencySampleRing(capacity = 128)
        assertEquals(0.0, ring.averageMs(), 0.001)
        assertEquals(0.0, ring.p95Ms(), 0.001)
        assertEquals(0.0, ring.jitterMs(), 0.001)

        for (i in 0 until 19) {
            ring.push(10_000L)
        }
        ring.push(30_000L)
        assertEquals(10.0, ring.p95Ms(), 0.01)
        ring.push(30_000L)
        assertEquals(30.0, ring.p95Ms(), 0.01)

        // Wrap around past capacity with alternating 8ms and 12ms samples.
        for (i in 0 until 200) {
            ring.push(if (i % 2 == 0) 8_000L else 12_000L)
        }
        assertEquals(10.0, ring.averageMs(), 0.01)
        assertEquals(12.0, ring.p95Ms(), 0.01)
        assertEquals(4.0, ring.jitterMs(), 0.01)

        val tracker = VideoDecoder.VideoTelemetryTracker()
        for (i in 0 until 20) {
            val spike = i >= 18
            val queueUs = if (spike) 4_000L else 1_000L
            val decodeUs = if (spike) 6_000L else 2_000L
            tracker.recordQueueWaitUs(queueUs)
            tracker.recordFrameDecoded(decodeUs = decodeUs, viewerTotalUs = queueUs + decodeUs)
        }
        tracker.recordQueueDrop(2)
        tracker.recordDecoderDrop(1)
        tracker.recordPacerDrop(3)

        val snap = tracker.snapshot()
        assertEquals(1.3, snap.queueMs, 0.01)
        assertEquals(4.0, snap.queueP95Ms, 0.01)
        assertEquals(2.4, snap.decodeMs, 0.01)
        assertEquals(6.0, snap.decodeP95Ms, 0.01)
        assertEquals(3.7, snap.viewerMs, 0.01)
        assertEquals(10.0, snap.viewerP95Ms, 0.01)
        // Single transition 3ms -> 10ms over 19 intervals = 7/19 ms jitter.
        assertEquals(7.0 / 19.0, snap.viewerJitterMs, 0.02)
        assertEquals(2L, snap.droppedQueue)
        assertEquals(1L, snap.droppedDecoder)
        assertEquals(3L, snap.droppedPacer)
        assertEquals(6L, snap.totalDroppedFrames)

        // Zero-alloc detailed timing tracker returns both decode and total viewer latency.
        val timing = VideoDecoder.DecodeTimingTracker(maxEntries = 4)
        timing.recordSubmit(ptsUs = 100L, nowNs = 5_000_000L, receivedNs = 3_500_000L)
        val outUs = LongArray(2)
        assertTrue(timing.completeDetailed(ptsUs = 100L, nowNs = 7_500_000L, outDurationsUs = outUs))
        assertEquals(2_500L, outUs[0]) // decode: 2.5ms
        assertEquals(4_000L, outUs[1]) // viewer total (queue + decode): 4.0ms
        assertFalse(timing.completeDetailed(ptsUs = 100L, nowNs = 8_000_000L, outDurationsUs = outUs))
    }

    @Test
    fun parsesExtendedP95JitterStatsAndFormatsHudRowsCompactly() {
        val stats = JsonParsers.parseStats(
            """{"ok":true,"width":2560,"height":1440,"targetFps":120,"codec":"HEVC","hdr":false,"fps":119.2,"videoBps":42000000.0,"rttMs":4.0,"rttP95Ms":7.5,"encodeMs":2.1,"encodeP95Ms":4.8,"e2eMs":4.1,"e2eP95Ms":8.5,"jitterMs":0.6,"lostPackets":1}"""
        )
        assertNotNull(stats)
        assertEquals(7.5, stats!!.rttP95Ms, 0.01)
        assertEquals(4.8, stats.encodeP95Ms, 0.01)
        assertEquals(8.5, stats.e2eP95Ms, 0.01)
        assertEquals(0.6, stats.jitterMs, 0.01)

        assertEquals("—", formatLatencyWithP95(0.0, 0.0))
        assertEquals("8.5 ms", formatLatencyWithP95(8.5, 0.0))
        assertEquals("8.5 · p95 11 ms", formatLatencyWithP95(8.5, 11.2))
        assertEquals("<1 · p95 2.3 ms", formatLatencyWithP95(0.4, 2.3))

        assertEquals("—", formatQueueJitter(0.0, 0.0))
        assertEquals("1.2 ms · ±0.4 ms", formatQueueJitter(1.2, 0.4))
        assertEquals("< 1 ms · ±0.0 ms", formatQueueJitter(0.3, 0.0))

        assertEquals("0", formatFrameDrops(VideoDecoder.VideoTelemetrySnapshot()))
        assertEquals(
            "6 (Q2 D1 P3)",
            formatFrameDrops(
                VideoDecoder.VideoTelemetrySnapshot(
                    droppedQueue = 2,
                    droppedDecoder = 1,
                    droppedPacer = 3
                )
            )
        )
    }

    @Test
    fun tieredLowLatencyFallbackKeepsOperatingRateBeforeStandardFallback() {
        val tier2Keys = VideoDecoder.buildLowLatencyIntegerKeys(
            apiLevel = 35,
            includeOperatingRate = true,
            includeVendorKeys = false
        )
        assertEquals(1, tier2Keys[VideoDecoder.KEY_LOW_LATENCY_NAME])
        assertEquals(0, tier2Keys[VideoDecoder.KEY_PRIORITY_NAME])
        assertEquals(Short.MAX_VALUE.toInt(), tier2Keys[VideoDecoder.KEY_OPERATING_RATE_NAME])
        assertFalse(tier2Keys.containsKey(VideoDecoder.KEY_VENDOR_QTI_LOW_LATENCY))

        val failedTiers = mutableListOf<Int>()
        val resTier1 = VideoDecoder.configureWithTieredFallback(
            configureFullLowLatency = { throw IllegalArgumentException("vendor key rejected") },
            configureOperatingRateOnly = { "op-rate-codec" },
            configureStandardFallback = { "std-codec" },
            onTierFailure = { tier, _ -> failedTiers.add(tier) }
        )
        assertEquals("op-rate-codec", resTier1.value)
        assertEquals(1, resTier1.tier)
        assertTrue(resTier1.usedFallback)
        assertEquals(listOf(0), failedTiers)

        failedTiers.clear()
        val resTier2 = VideoDecoder.configureWithTieredFallback(
            configureFullLowLatency = { throw IllegalArgumentException("vendor key rejected") },
            configureOperatingRateOnly = { throw IllegalArgumentException("op-rate rejected") },
            configureStandardFallback = { "std-codec" },
            onTierFailure = { tier, _ -> failedTiers.add(tier) }
        )
        assertEquals("std-codec", resTier2.value)
        assertEquals(2, resTier2.tier)
        assertEquals(listOf(0, 1), failedTiers)
    }

    @Test
    fun adaptivePresentQueueMatchesDesktopJitterHysteresisLowMotionAndZeroIdleStall() {
        val ms = 1_000_000L
        val cadence120Ns = 1_000_000_000L / 120L

        // 1. Clean LAN at 120Hz -> target stays 1 frame (minimal latency).
        val clean = VideoDecoder.AdaptivePresentQueue<Int>(120)
        var t = 1_000_000_000L
        for (i in 0 until 60) {
            clean.push(i, 20_000, VideoDecoder.FramePacingMode.BALANCED, t)
            clean.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            t += cadence120Ns
        }
        assertEquals(1, clean.targetFrames(VideoDecoder.FramePacingMode.BALANCED))

        // 2. Jittery Wi-Fi (~14ms tail excess over 2s window) -> target adapts to 2..3 frames.
        val jittery = VideoDecoder.AdaptivePresentQueue<Int>(120)
        t = 1_000_000_000L
        for (i in 0 until 40) {
            jittery.push(i, 20_000, VideoDecoder.FramePacingMode.BALANCED, t)
            jittery.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            val step = if (i % 10 == 0) cadence120Ns + 14 * ms else cadence120Ns
            t += step
        }
        val adaptedTarget = jittery.targetFrames(VideoDecoder.FramePacingMode.BALANCED)
        assertTrue("Expected target >= 2 under 14ms jitter, got $adaptedTarget", adaptedTarget in 2..4)

        // 3. Zero idle-frame stall: after empty queue triggers priming, a single idle frame is
        // released once BALANCED_MAX_PRIME_WAIT_NS (36ms) elapses instead of stalling forever.
        val idle = VideoDecoder.AdaptivePresentQueue<Int>(120)
        t = 2_000_000_000L
        // Seed jitter so target >= 2
        for (i in 0 until 12) {
            idle.push(i, 10_000, VideoDecoder.FramePacingMode.BALANCED, t)
            idle.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            t += if (i % 3 == 0) cadence120Ns + 16 * ms else cadence120Ns
        }
        // Empty pop enters priming mode
        val emptyPop = idle.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
        assertNull(emptyPop.frame)
        assertFalse(emptyPop.hasMore)

        // Single idle frame arrives after mouse nudge (>120ms idle gap does not pollute jitter)
        t += 200 * ms
        idle.push(999, 10_000, VideoDecoder.FramePacingMode.BALANCED, t)
        val firstPrimeWait = idle.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
        assertNull(firstPrimeWait.frame)
        assertTrue(firstPrimeWait.hasMore)

        // After 36ms max prime wait, single frame is released cleanly with zero stall.
        val afterPrimeWait = idle.popForVsync(
            VideoDecoder.FramePacingMode.BALANCED,
            t + VideoDecoder.BALANCED_MAX_PRIME_WAIT_NS
        )
        assertEquals(999, afterPrimeWait.frame)
        assertFalse(afterPrimeWait.hasMore)

        // 4. Trim hysteresis (6 vsyncs) + low-motion trim preference (<0.7x avg bytes, never newest).
        val trimQ = VideoDecoder.AdaptivePresentQueue<Int>(120)
        t = 5_000_000_000L
        // Establish avgFrameBytes ~= 50_000
        for (i in 0 until 30) {
            trimQ.push(i, 50_000, VideoDecoder.FramePacingMode.BALANCED, t)
            trimQ.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            t += cadence120Ns
        }
        assertEquals(1, trimQ.targetFrames(VideoDecoder.FramePacingMode.BALANCED))
        // Push 3 frames (target + 2 = 3 -> len > target + 1): middle frame is tiny low-motion (5_000 < 0.7 * 50_000).
        trimQ.push(101, 50_000, VideoDecoder.FramePacingMode.BALANCED, t)
        trimQ.push(102, 5_000, VideoDecoder.FramePacingMode.BALANCED, t + 1 * ms)
        trimQ.push(103, 50_000, VideoDecoder.FramePacingMode.BALANCED, t + 2 * ms)
        // First 5 vsyncs maintain len=3 without trimming (hysteresis = 6)
        for (k in 0 until VideoDecoder.BALANCED_TRIM_HYSTERESIS_VSYNCS - 1) {
            val res = trimQ.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t + (k + 1) * cadence120Ns)
            assertTrue(res.droppedItems.isEmpty())
            trimQ.push(200 + k, 50_000, VideoDecoder.FramePacingMode.BALANCED, t + (k + 1) * cadence120Ns)
        }
        // Inject a low-motion candidate among older frames before the 6th hysteresis vsync
        val beforeTrim = trimQ.popForVsync(
            VideoDecoder.FramePacingMode.BALANCED,
            t + VideoDecoder.BALANCED_TRIM_HYSTERESIS_VSYNCS * cadence120Ns
        )
        assertEquals(1, beforeTrim.droppedItems.size)

        // Direct low-motion preference check on overflow cap: newest is never evicted, low-motion older frame is.
        val lowMotion = VideoDecoder.AdaptivePresentQueue<Int>(120)
        t = 9_000_000_000L
        for (i in 0 until 20) {
            lowMotion.push(i, 60_000, VideoDecoder.FramePacingMode.BALANCED, t)
            lowMotion.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            t += cadence120Ns
        }
        lowMotion.push(1, 60_000, VideoDecoder.FramePacingMode.BALANCED, t)
        lowMotion.push(2, 4_000, VideoDecoder.FramePacingMode.BALANCED, t + 1 * ms) // low-motion
        lowMotion.push(3, 60_000, VideoDecoder.FramePacingMode.BALANCED, t + 2 * ms)
        lowMotion.push(4, 60_000, VideoDecoder.FramePacingMode.BALANCED, t + 3 * ms)
        // Cap is 4; pushing frame 5 triggers eviction -> must evict frame 2 (low-motion), NOT frame 1 or newest frame 5!
        val overflowRes = lowMotion.push(5, 60_000, VideoDecoder.FramePacingMode.BALANCED, t + 4 * ms)
        assertEquals(listOf(2), overflowRes.evicted)

        // 5. Sustained 1-frame surplus drains after STEADY_SURPLUS_TRIM_VSYNCS (26) vsyncs.
        val surplus = VideoDecoder.AdaptivePresentQueue<Int>(120)
        t = 12_000_000_000L
        surplus.push(0, 40_000, VideoDecoder.FramePacingMode.BALANCED, t)
        surplus.push(1, 40_000, VideoDecoder.FramePacingMode.BALANCED, t + 1 * ms)
        var trimmed = false
        for (v in 1..VideoDecoder.STEADY_SURPLUS_TRIM_VSYNCS + 2) {
            t += cadence120Ns
            surplus.push(10 + v, 40_000, VideoDecoder.FramePacingMode.BALANCED, t)
            val pop = surplus.popForVsync(VideoDecoder.FramePacingMode.BALANCED, t)
            if (pop.droppedItems.isNotEmpty()) {
                trimmed = true
                break
            }
        }
        assertTrue("Expected sustained 1-frame surplus to drain within steady surplus window", trimmed)
    }

    @Test
    fun tracksPresentIntervalsStuttersRfiAndFormatsTransportAndPresentHud() {
        val tracker = VideoDecoder.VideoTelemetryTracker()
        val ms = 1_000_000L
        var nowNs = 10_000_000_000L
        // 120Hz nominal = 8.33ms, stutter threshold = max(14.58ms, 15ms) = 15ms
        tracker.recordPresentInterval(nowNs, targetFps = 120)
        for (i in 0 until 18) {
            nowNs += 8_333_000L
            tracker.recordPresentInterval(nowNs, targetFps = 120)
        }
        // Inject one 22ms stutter spike
        nowNs += 22 * ms
        tracker.recordPresentInterval(nowNs, targetFps = 120)
        // Idle gap > 250ms must NOT count as stutter
        nowNs += 400 * ms
        tracker.recordPresentInterval(nowNs, targetFps = 120)

        tracker.recordPresentQueueState(depth = 1, targetFrames = 2)
        tracker.recordRfiRecovery(2)

        val snap = tracker.snapshot()
        assertEquals(1L, snap.presentStutters)
        assertEquals(22.0, snap.presentIntervalMaxMs, 0.1)
        assertTrue(snap.presentIntervalP95Ms >= 8.3)
        assertEquals(1, snap.presentQueueDepth)
        assertEquals(2, snap.jitterBufferTargetFrames)
        assertEquals(2L, snap.rfiRecoveryFrames)

        val udpStats = StreamStats(
            width = 2656,
            height = 1220,
            udpVideoActive = true,
            supportsRfi = true,
            rfiRecoveryFrames = 2,
            fecRecoveredFrames = 5
        )
        assertEquals("UDP · RFI 2 · FEC 5", formatTransportTelemetry(udpStats, snap))
        assertEquals("QUIC", formatTransportTelemetry(StreamStats(width = 1920, height = 1080)))
        assertEquals("—", formatTransportTelemetry(StreamStats()))
        assertTrue(formatPresentPacing(snap).contains("1 stut · PQ 1/2"))
    }

    @Test
    fun frameInputQueuePreservesRfiRecoveryFramesUnderOverflow() {
        val queue = VideoDecoder.FrameInputQueue(capacity = 2)
        fun frame(id: Byte, keyframe: Boolean = false, rfi: Boolean = false) = VideoDecoder.EncodedFrame(
            codecType = VideoDecoder.CODEC_HEVC,
            keyframe = keyframe,
            width = 1920,
            height = 1080,
            hdr = false,
            data = byteArrayOf(id),
            rfiRecovery = rfi
        )

        // RFI recovery frame at head is preserved when regular P-frames overflow capacity.
        assertEquals(0, queue.enqueue(frame(1, rfi = true)))
        assertEquals(0, queue.enqueue(frame(2)))
        assertEquals(1, queue.enqueue(frame(3)))
        val first = queue.pollNow()!!
        assertTrue(first.rfiRecovery)
        assertEquals(1.toByte(), first.data[0])
        assertEquals(2.toByte(), queue.pollNow()!!.data[0])
        assertNull(queue.pollNow())
    }

    @Test
    fun vfrStaticDesktopIntervalsDoNotCountAsStuttersOrInflatePresentP95() {
        val tracker = VideoDecoder.VideoTelemetryTracker()
        val ms = 1_000_000L
        var nowNs = 20_000_000_000L

        // Initial active burst at 60 fps (~16.6ms cadence)
        tracker.recordPresentInterval(nowNs, targetFps = 60)
        for (i in 0 until 10) {
            nowNs += 16_667_000L
            tracker.recordPresentInterval(nowNs, targetFps = 60)
        }

        // Simulate idle / static screen VFR gaps (100ms, 166ms, 240ms) plus isolated cursor wake-ups (70ms)
        for (gapMs in longArrayOf(100, 166, 240, 166, 70, 180, 166, 65, 220)) {
            nowNs += gapMs * ms
            tracker.recordPresentInterval(nowNs, targetFps = 60)
        }

        val snap = tracker.snapshot()
        assertEquals(0L, snap.presentStutters)
        assertTrue(snap.presentIntervalP95Ms <= 20.0)
    }
}
