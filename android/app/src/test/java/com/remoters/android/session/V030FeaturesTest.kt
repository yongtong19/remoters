package com.remoters.android.session

import android.view.Surface
import com.remoters.android.input.InputSink
import com.remoters.android.input.PcModifier
import com.remoters.android.input.PcVirtualKeys
import com.remoters.android.input.StickyModifierController
import com.remoters.android.input.TouchInputHandler
import com.remoters.android.nativebridge.SessionCallback
import com.remoters.android.ui.AppThemeMode
import com.remoters.android.video.VideoDecoder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.Executor

class V030FeaturesTest {

    private class FakeScheduledTask(
        val delayMs: Long,
        val runnable: Runnable
    ) : CancellableTask {
        var cancelled: Boolean = false
        override fun cancel() {
            cancelled = true
        }
    }

    private class FakeReconnectScheduler : ReconnectScheduler {
        val scheduled = mutableListOf<FakeScheduledTask>()
        override fun schedule(delayMs: Long, task: Runnable): CancellableTask {
            val item = FakeScheduledTask(delayMs, task)
            scheduled.add(item)
            return item
        }

        fun runLatestIfActive() {
            val latest = scheduled.lastOrNull() ?: return
            if (!latest.cancelled) {
                latest.runnable.run()
            }
        }
    }

    private class StubNativeAdapter : SessionNativeAdapter {
        private var nextHandle = 500L
        val startedRequests = mutableListOf<SessionLaunchRequest>()
        val callbacks = mutableMapOf<Long, SessionCallback>()
        val sentFileBatches = mutableListOf<Triple<Long, Long, String>>()
        var acceptFileBatch = true

        override fun probeSupportedCodecsMask(): Int = 7
        override fun sessionStart(
            request: SessionLaunchRequest,
            supportedCodecs: Int,
            callback: SessionCallback
        ): Long {
            val h = nextHandle++
            startedRequests.add(request)
            callbacks[h] = callback
            return h
        }

        override fun sessionStop(handle: Long) = Unit
        override fun sessionSetBitrate(handle: Long, bitrateMbps: Int) = Unit
        override fun sessionSetAudioMuted(handle: Long, muted: Boolean) = Unit
        override fun sessionReleaseAll(handle: Long) = Unit
        override fun sessionSendPointerMove(handle: Long, x: Int, y: Int) = Unit
        override fun sessionSendPointerButton(handle: Long, x: Int, y: Int, button: Int, down: Boolean) = Unit
        override fun sessionSendScroll(handle: Long, x: Int, y: Int, vertical: Int, horizontal: Int) = Unit
        override fun sessionSendKey(handle: Long, vkCode: Int, down: Boolean) = Unit
        override fun sessionSendGamepad(
            handle: Long,
            slot: Int,
            connected: Boolean,
            buttons: Int,
            lt: Int,
            rt: Int,
            lx: Int,
            ly: Int,
            rx: Int,
            ry: Int
        ) = Unit

        override fun sessionSendFileBatch(handle: Long, transferId: Long, entriesJson: String): Boolean {
            sentFileBatches.add(Triple(handle, transferId, entriesJson))
            return acceptFileBatch
        }
    }

    private class NoopVideoEngine : SessionVideoEngine {
        override val averageDecodeMs: Double = 1.0
        override fun setHdr(enabled: Boolean) = Unit
        override fun setFramePacingMode(mode: VideoDecoder.FramePacingMode) = Unit
        override fun setOnOutputFormatChangedListener(listener: ((width: Int, height: Int) -> Unit)?) = Unit
        override fun setSurface(surface: Surface?) = Unit
        override fun decodeFrame(
            codecType: Int,
            keyframe: Boolean,
            width: Int,
            height: Int,
            data: ByteArray,
            rfiRecovery: Boolean
        ) = Unit

        override fun release() = Unit
    }

    private class NoopAudioEngine : SessionAudioEngine {
        private var muted = false
        override fun setMuted(muted: Boolean) {
            this.muted = muted
        }

        override fun isMuted(): Boolean = muted
        override fun pushPcm(pcm16Le: ByteArray, sampleRate: Int, channels: Int) = Unit
        override fun release() = Unit
    }

    @Test
    fun reconnectPolicyBackoffAndTransientClassification() {
        assertEquals(1_000L, ReconnectPolicy.delayForAttemptMs(1))
        assertEquals(2_000L, ReconnectPolicy.delayForAttemptMs(2))
        assertEquals(4_000L, ReconnectPolicy.delayForAttemptMs(3))

        assertTrue(ReconnectPolicy.isTransientDisconnect("QUIC idle timeout", wasEverConnected = true, closedLocally = false))
        assertTrue(ReconnectPolicy.isTransientDisconnect("Connection reset by peer", wasEverConnected = true, closedLocally = false))

        // Never reconnect on user close, never-connected failure, clean stop, or auth/pairing rejection
        assertFalse(ReconnectPolicy.isTransientDisconnect("QUIC idle timeout", wasEverConnected = true, closedLocally = true))
        assertFalse(ReconnectPolicy.isTransientDisconnect("QUIC idle timeout", wasEverConnected = false, closedLocally = false))
        assertFalse(ReconnectPolicy.isTransientDisconnect(null, wasEverConnected = true, closedLocally = false))
        assertFalse(ReconnectPolicy.isTransientDisconnect("Invalid pairing code", wasEverConnected = true, closedLocally = false))
        assertFalse(ReconnectPolicy.isTransientDisconnect("Host rejected connection", wasEverConnected = true, closedLocally = false))
        assertFalse(ReconnectPolicy.isTransientDisconnect("Disconnected by host", wasEverConnected = true, closedLocally = false))
    }

    @Test
    fun autoReconnectUsesExponentialBackoffPreservesPreferencesAndSupportsRetryNow() {
        val native = StubNativeAdapter()
        val scheduler = FakeReconnectScheduler()
        val coordinator = SessionCoordinator(
            nativeAdapter = native,
            videoFactory = { NoopVideoEngine() },
            audioFactory = { NoopAudioEngine() },
            ioExecutor = Executor { it.run() },
            reconnectScheduler = scheduler
        )
        coordinator.attachForeground(null)

        val session = coordinator.connectOrSwitch(
            SessionLaunchRequest(
                title = "Workstation",
                address = "192.0.2.20:47821",
                code = "PAIR-9999",
                width = 2560,
                height = 1440,
                codecPref = 2,
                hdr = true,
                maxFps = 120,
                bitrateMbps = 80,
                accountServerUrl = "https://acct.example.invalid",
                authToken = "tok",
                deviceId = "dev-1"
            )
        ).session

        val h1 = session.nativeHandle
        native.callbacks[h1]!!.onReady(viewOnly = false, hdr = true)
        assertEquals(SessionConnectionState.CONNECTED, session.connectionState)

        // Drop 1 -> RECONNECTING (1/3) scheduled in 1000ms
        native.callbacks[h1]!!.onClosed("Network unreachable")
        assertEquals(SessionConnectionState.RECONNECTING, session.connectionState)
        assertEquals(1, session.state.value.reconnectAttempt)
        assertEquals(3, session.state.value.reconnectMaxAttempts)
        assertEquals(listOf(1_000L), scheduler.scheduled.map { it.delayMs })

        // Timer fires -> reconnect attempt 1 preserves all stream preferences
        scheduler.runLatestIfActive()
        val req2 = native.startedRequests.last()
        assertEquals(2560, req2.width)
        assertEquals(1440, req2.height)
        assertEquals(2, req2.codecPref)
        assertTrue(req2.hdr)
        assertEquals(120, req2.maxFps)
        assertEquals(80, req2.bitrateMbps)
        assertTrue(req2.hasRelayFallback)

        // Drop 2 -> RECONNECTING (2/3) scheduled in 2000ms; user taps Retry now
        val h2 = session.nativeHandle
        native.callbacks[h2]!!.onClosed("Connection timed out")
        assertEquals(2, session.state.value.reconnectAttempt)
        assertEquals(listOf(1_000L, 2_000L), scheduler.scheduled.map { it.delayMs })
        assertTrue(coordinator.retryReconnectNow(session.id))
        assertTrue(scheduler.scheduled.last().cancelled)

        // Drop 3 -> RECONNECTING (3/3) scheduled in 4000ms
        val h3 = session.nativeHandle
        native.callbacks[h3]!!.onClosed("Connection timed out")
        assertEquals(3, session.state.value.reconnectAttempt)
        assertEquals(listOf(1_000L, 2_000L, 4_000L), scheduler.scheduled.map { it.delayMs })
        scheduler.runLatestIfActive()

        // Attempt 3 also fails -> exhausted -> CLOSED
        val h4 = session.nativeHandle
        native.callbacks[h4]!!.onClosed("Connection timed out")
        assertEquals(SessionConnectionState.CLOSED, session.connectionState)
        assertEquals(0, session.state.value.reconnectAttempt)
        assertEquals("Connection timed out", session.lastError)
    }

    @Test
    fun fileTransferSendProgressCompletionAndReceiveJsonParsing() {
        val native = StubNativeAdapter()
        val coordinator = SessionCoordinator(
            nativeAdapter = native,
            videoFactory = { NoopVideoEngine() },
            audioFactory = { NoopAudioEngine() },
            ioExecutor = Executor { it.run() }
        )
        val receivedBatches = mutableListOf<ReceivedFileBatchPayload>()
        val finishedIds = mutableListOf<Long>()
        coordinator.setFileTransferHandlers(
            onFileBatchReceived = { _, batch -> receivedBatches.add(batch) },
            onFileTransferFinished = { _, id -> finishedIds.add(id) }
        )

        val session = coordinator.connectOrSwitch(
            SessionLaunchRequest(address = "192.0.2.30:47821", code = "FILES")
        ).session
        val cb = native.callbacks[session.nativeHandle]!!
        cb.onReady(viewOnly = false, hdr = false)

        val txId = coordinator.allocateTransferId()
        assertTrue(
            coordinator.sendFileBatch(
                session.id,
                txId,
                listOf(OutboundFileEntry("spec.pdf", "/cache/outbound/spec.pdf"))
            )
        )
        assertEquals(1, native.sentFileBatches.size)
        assertNotNull(session.state.value.fileTransferProgress)

        cb.onFileTransferProgress(txId, 0, 1, 512L, 1024L)
        assertEquals(0.5f, session.state.value.fileTransferProgress!!.progressFraction, 0.01f)

        cb.onFileTransferCompleted(txId, 1024L, null)
        assertNull(session.state.value.fileTransferProgress)
        assertEquals(listOf(txId), finishedIds)
        assertEquals(1, session.state.value.fileTransferNotice?.fileCount)
        assertNull(session.state.value.fileTransferNotice?.error)

        // Incoming file batch JSON from host
        cb.onFileBatchReceivedJson(
            """{"batchId":9,"stagingDir":"/cache/incoming/9","totalBytes":2048,"files":[{"relativePath":"photo.png","savedPath":"/cache/incoming/9/photo.png","bytes":2048}]}"""
        )
        assertEquals(1, receivedBatches.size)
        assertEquals("photo.png", receivedBatches[0].files[0].relativePath)

        // Sanitization and deduplication helpers
        assertEquals("notes_1_.txt", SessionFileTransfer.sanitizeFileName("../dir/notes<1>.txt"))
        val used = mutableSetOf<String>()
        assertEquals("doc.pdf", SessionFileTransfer.deduplicateName("doc.pdf", used))
        assertEquals("doc (2).pdf", SessionFileTransfer.deduplicateName("doc.pdf", used))
    }

    @Test
    fun quickShortcutsDefaultCombosCustomizationAndCapturedPointerInput() {
        // Verify default quick shortcut set contains required shortcuts including Esc
        val labels = PcVirtualKeys.DEFAULT_QUICK_SHORTCUTS.map { it.label }
        assertEquals(
            listOf("Ctrl+C", "Ctrl+V", "Ctrl+Z", "Ctrl+A", "Alt+Tab", "Win+D", "Esc"),
            labels
        )

        val keys = mutableListOf<Pair<Int, Boolean>>()
        val moves = mutableListOf<Pair<Int, Int>>()
        val buttons = mutableListOf<Triple<Int, Boolean, Pair<Int, Int>>>()
        val scrolls = mutableListOf<Pair<Int, Int>>()
        val sink = object : InputSink {
            override fun sendPointerMove(x: Int, y: Int) {
                moves.add(x to y)
            }

            override fun sendPointerButton(x: Int, y: Int, button: Int, down: Boolean) {
                buttons.add(Triple(button, down, x to y))
            }

            override fun sendScroll(x: Int, y: Int, vertical: Int, horizontal: Int) {
                scrolls.add(vertical to horizontal)
            }

            override fun sendKey(vkCode: Int, down: Boolean) {
                keys.add(vkCode to down)
            }
        }

        val sticky = StickyModifierController(sink)
        // Single-key Esc shortcut sends only Esc down+up
        sticky.sendShortcut(PcVirtualKeys.DEFAULT_QUICK_SHORTCUTS.first { it.label == "Esc" })
        assertEquals(
            listOf(PcVirtualKeys.VK_ESCAPE to true, PcVirtualKeys.VK_ESCAPE to false),
            keys
        )

        // Toggle customization adds Ctrl+S and prevents removing the very last shortcut
        val added = PcVirtualKeys.toggleQuickShortcutId(PcVirtualKeys.DEFAULT_QUICK_SHORTCUT_IDS, "ctrl_s")
        assertTrue("ctrl_s" in added)
        val single = PcVirtualKeys.toggleQuickShortcutId(listOf("esc"), "esc")
        assertEquals(listOf("esc"), single)

        // Hardware mouse pointer capture relative delta + buttons + scroll
        val touchHandler = TouchInputHandler(sink = sink)
        touchHandler.updateFrameSize(1920, 1080)
        val startX = touchHandler.cursorX
        touchHandler.handleCapturedPointerDelta(
            dx = 192f,
            dy = 0f,
            scrollVerticalTicks = 1f,
            scrollHorizontalTicks = 0f,
            buttonMask = TouchInputHandler.CAPTURED_BTN_LEFT or TouchInputHandler.CAPTURED_BTN_RIGHT
        )
        assertTrue(touchHandler.cursorX > startX)
        assertEquals(1, moves.size)
        assertEquals(listOf(120 to 0), scrolls)
        assertEquals(
            listOf(TouchInputHandler.BUTTON_LEFT to true, TouchInputHandler.BUTTON_RIGHT to true),
            buttons.map { it.first to it.second }
        )

        buttons.clear()
        touchHandler.releaseCapturedButtons()
        assertEquals(
            listOf(TouchInputHandler.BUTTON_LEFT to false, TouchInputHandler.BUTTON_RIGHT to false),
            buttons.map { it.first to it.second }
        )

        // Theme mode resolution
        assertEquals(AppThemeMode.SYSTEM, AppThemeMode.fromStorageKey(null))
        assertEquals(AppThemeMode.DARK, AppThemeMode.fromStorageKey("dark"))
        assertEquals(AppThemeMode.LIGHT, AppThemeMode.fromStorageKey("LIGHT"))
        assertTrue(AppThemeMode.DARK.isDark(systemDark = false))
        assertFalse(AppThemeMode.LIGHT.isDark(systemDark = true))
        assertTrue(AppThemeMode.SYSTEM.isDark(systemDark = true))
        assertFalse(AppThemeMode.SYSTEM.isDark(systemDark = false))
    }
}
