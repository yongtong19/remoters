package com.remoters.android.session

import android.content.Context
import android.net.Uri
import android.view.Surface
import com.remoters.android.audio.AudioPlayer
import com.remoters.android.nativebridge.NativeBridge
import com.remoters.android.nativebridge.SessionCallback
import com.remoters.android.ui.JsonParsers
import com.remoters.android.ui.StreamStats
import com.remoters.android.video.VideoDecoder
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.hypot

enum class SessionConnectionState {
    CONNECTING,
    CONNECTED,
    RECONNECTING,
    CLOSED
}

data class SessionLaunchRequest(
    val title: String = "",
    val address: String,
    val code: String,
    val width: Int = 0,
    val height: Int = 0,
    val codecPref: Int = 0,
    val supportedCodecs: Int = -1,
    val hdr: Boolean = false,
    val maxFps: Int = 0,
    val bitrateMbps: Int = 0,
    val framePacingMode: VideoDecoder.FramePacingMode = VideoDecoder.FramePacingMode.LOWEST_LATENCY,
    val accountServerUrl: String? = null,
    val authToken: String? = null,
    val deviceId: String? = null
) {
    val hasRelayFallback: Boolean
        get() = !accountServerUrl.isNullOrBlank() &&
            !authToken.isNullOrBlank() &&
            !deviceId.isNullOrBlank()
}

data class ManagedSessionSnapshot(
    val nativeHandle: Long = 0L,
    val connectionState: SessionConnectionState = SessionConnectionState.CONNECTING,
    val stats: StreamStats = StreamStats(),
    val decodeMs: Double = 0.0,
    val videoTelemetry: VideoDecoder.VideoTelemetrySnapshot = VideoDecoder.VideoTelemetrySnapshot(),
    val requestedWidth: Int = 0,
    val requestedHeight: Int = 0,
    val requestedMaxFps: Int = 0,
    val codecPref: Int = 0,
    val supportedCodecs: Int = -1,
    val bitrateMbps: Int = 0,
    val framePacingMode: VideoDecoder.FramePacingMode = VideoDecoder.FramePacingMode.LOWEST_LATENCY,
    val audioMuted: Boolean = false,
    val backgroundMuted: Boolean = false,
    val canControl: Boolean = true,
    val hdr: Boolean = false,
    val lastError: String? = null,
    val frameWidth: Int = 0,
    val frameHeight: Int = 0,
    val reconnectAttempt: Int = 0,
    val reconnectMaxAttempts: Int = ReconnectPolicy.MAX_ATTEMPTS,
    val fileTransferProgress: FileTransferProgressState? = null,
    val fileTransferNotice: FileTransferEventNotice? = null
) {
    val effectiveAudioMuted: Boolean
        get() = audioMuted || backgroundMuted

    val effectiveE2eMs: Double
        get() {
            if (!stats.e2eMs.isFinite() || stats.e2eMs <= 0.0) return 0.0
            val viewerMs = when {
                videoTelemetry.viewerMs > 0.0 -> videoTelemetry.viewerMs
                decodeMs > 0.0 -> decodeMs
                else -> 0.0
            }
            return stats.e2eMs + viewerMs
        }

    val effectiveE2eP95Ms: Double
        get() {
            if (!stats.e2eP95Ms.isFinite() || stats.e2eP95Ms <= 0.0) return 0.0
            val viewerP95Ms = when {
                videoTelemetry.viewerP95Ms > 0.0 -> videoTelemetry.viewerP95Ms
                videoTelemetry.decodeP95Ms > 0.0 -> videoTelemetry.decodeP95Ms
                decodeMs > 0.0 -> decodeMs
                else -> 0.0
            }
            return (stats.e2eP95Ms + viewerP95Ms).coerceAtLeast(effectiveE2eMs)
        }

    val effectiveJitterMs: Double
        get() {
            val s = if (stats.jitterMs.isFinite() && stats.jitterMs > 0.0) stats.jitterMs else 0.0
            val v = if (videoTelemetry.viewerJitterMs.isFinite() && videoTelemetry.viewerJitterMs > 0.0) {
                videoTelemetry.viewerJitterMs
            } else {
                0.0
            }
            return if (s == 0.0 && v == 0.0) 0.0 else hypot(s, v)
        }
}

interface SessionNativeAdapter {
    fun probeSupportedCodecsMask(): Int
    fun sessionStart(request: SessionLaunchRequest, supportedCodecs: Int, callback: SessionCallback): Long
    fun sessionStop(handle: Long)
    fun sessionSetBitrate(handle: Long, bitrateMbps: Int)
    fun sessionSetAudioMuted(handle: Long, muted: Boolean)
    fun sessionReleaseAll(handle: Long)
    fun sessionSendPointerMove(handle: Long, x: Int, y: Int)
    fun sessionSendPointerButton(handle: Long, x: Int, y: Int, button: Int, down: Boolean)
    fun sessionSendScroll(handle: Long, x: Int, y: Int, vertical: Int, horizontal: Int)
    fun sessionSendKey(handle: Long, vkCode: Int, down: Boolean)
    fun sessionSendGamepad(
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
    )
    fun sessionSendFileBatch(handle: Long, transferId: Long, entriesJson: String): Boolean = false
}

interface SessionVideoEngine {
    val averageDecodeMs: Double
    fun telemetrySnapshot(): VideoDecoder.VideoTelemetrySnapshot =
        VideoDecoder.VideoTelemetrySnapshot(decodeMs = averageDecodeMs)
    fun setHdr(enabled: Boolean)
    fun setFramePacingMode(mode: VideoDecoder.FramePacingMode)
    fun setTargetFps(fps: Int) = Unit
    fun setOnOutputFormatChangedListener(listener: ((width: Int, height: Int) -> Unit)?)
    fun setSurface(surface: Surface?)
    fun decodeFrame(
        codecType: Int,
        keyframe: Boolean,
        width: Int,
        height: Int,
        data: ByteArray,
        rfiRecovery: Boolean = false
    )
    fun release()
}

interface SessionAudioEngine {
    fun setMuted(muted: Boolean)
    fun isMuted(): Boolean
    fun pushPcm(pcm16Le: ByteArray, sampleRate: Int, channels: Int)
    fun release()
}

private class AndroidNativeAdapter : SessionNativeAdapter {
    override fun probeSupportedCodecsMask(): Int = VideoDecoder.probeSupportedCodecsMask()

    override fun sessionStart(
        request: SessionLaunchRequest,
        supportedCodecs: Int,
        callback: SessionCallback
    ): Long = if (request.hasRelayFallback) {
        NativeBridge.sessionStartWithRelay(
            request.address,
            request.code,
            request.width,
            request.height,
            request.codecPref,
            supportedCodecs,
            request.hdr,
            request.maxFps,
            request.bitrateMbps,
            request.accountServerUrl,
            request.authToken,
            request.deviceId,
            callback
        )
    } else {
        NativeBridge.sessionStart(
            request.address,
            request.code,
            request.width,
            request.height,
            request.codecPref,
            supportedCodecs,
            request.hdr,
            request.maxFps,
            request.bitrateMbps,
            callback
        )
    }

    override fun sessionStop(handle: Long) = NativeBridge.sessionStop(handle)
    override fun sessionSetBitrate(handle: Long, bitrateMbps: Int) =
        NativeBridge.sessionSetBitrate(handle, bitrateMbps)

    override fun sessionSetAudioMuted(handle: Long, muted: Boolean) =
        NativeBridge.sessionSetAudioMuted(handle, muted)

    override fun sessionReleaseAll(handle: Long) = NativeBridge.sessionReleaseAll(handle)

    override fun sessionSendPointerMove(handle: Long, x: Int, y: Int) =
        NativeBridge.sessionSendPointerMove(handle, x, y)

    override fun sessionSendPointerButton(handle: Long, x: Int, y: Int, button: Int, down: Boolean) =
        NativeBridge.sessionSendPointerButton(handle, x, y, button, down)

    override fun sessionSendScroll(handle: Long, x: Int, y: Int, vertical: Int, horizontal: Int) =
        NativeBridge.sessionSendScroll(handle, x, y, vertical, horizontal)

    override fun sessionSendKey(handle: Long, vkCode: Int, down: Boolean) =
        NativeBridge.sessionSendKey(handle, vkCode, down)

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
    ) = NativeBridge.sessionSendGamepad(handle, slot, connected, buttons, lt, rt, lx, ly, rx, ry)

    override fun sessionSendFileBatch(handle: Long, transferId: Long, entriesJson: String): Boolean =
        NativeBridge.sessionSendFileBatch(handle, transferId, entriesJson)
}

private class AndroidVideoEngine(
    private val decoder: VideoDecoder = VideoDecoder()
) : SessionVideoEngine {
    override val averageDecodeMs: Double get() = decoder.averageDecodeMs
    override fun telemetrySnapshot(): VideoDecoder.VideoTelemetrySnapshot = decoder.telemetrySnapshot()
    override fun setHdr(enabled: Boolean) = decoder.setHdr(enabled)
    override fun setFramePacingMode(mode: VideoDecoder.FramePacingMode) =
        decoder.setFramePacingMode(mode)

    override fun setTargetFps(fps: Int) = decoder.setTargetFps(fps)

    override fun setOnOutputFormatChangedListener(listener: ((width: Int, height: Int) -> Unit)?) =
        decoder.setOnOutputFormatChangedListener(listener)

    override fun setSurface(surface: Surface?) = decoder.setSurface(surface)
    override fun decodeFrame(
        codecType: Int,
        keyframe: Boolean,
        width: Int,
        height: Int,
        data: ByteArray,
        rfiRecovery: Boolean
    ) = decoder.decodeFrame(codecType, keyframe, width, height, data, rfiRecovery)

    override fun release() = decoder.release()
}

private class AndroidAudioEngine(
    private val player: AudioPlayer = AudioPlayer()
) : SessionAudioEngine {
    override fun setMuted(muted: Boolean) = player.setMuted(muted)
    override fun isMuted(): Boolean = player.isMuted()
    override fun pushPcm(pcm16Le: ByteArray, sampleRate: Int, channels: Int) =
        player.pushPcm(pcm16Le, sampleRate, channels)

    override fun release() = player.release()
}

class ManagedSession internal constructor(
    val id: String,
    val title: String,
    val address: String,
    val code: String,
    val videoDecoder: SessionVideoEngine,
    val audioPlayer: SessionAudioEngine,
    initialSnapshot: ManagedSessionSnapshot,
    val accountServerUrl: String? = null,
    val authToken: String? = null,
    val deviceId: String? = null
) {
    private val _state = MutableStateFlow(initialSnapshot)
    val state: StateFlow<ManagedSessionSnapshot> = _state.asStateFlow()

    internal val closedLocally = AtomicBoolean(false)
    internal val hasBeenConnected = AtomicBoolean(false)
    internal val sessionGeneration = AtomicInteger(0)
    internal val pendingReconnectTask = AtomicReference<CancellableTask?>(null)
    internal val outboundFileNames = ConcurrentHashMap<Long, List<String>>()
    @Volatile
    internal var lastContainerWidth: Int = 0
    @Volatile
    internal var lastContainerHeight: Int = 0

    internal fun cancelPendingReconnect() {
        pendingReconnectTask.getAndSet(null)?.cancel()
    }

    val nativeHandle: Long get() = _state.value.nativeHandle
    val stats: StreamStats get() = _state.value.stats
    val decodeMs: Double get() = _state.value.decodeMs
    val requestedWidth: Int get() = _state.value.requestedWidth
    val requestedHeight: Int get() = _state.value.requestedHeight
    val requestedMaxFps: Int get() = _state.value.requestedMaxFps
    val codecPref: Int get() = _state.value.codecPref
    val supportedCodecs: Int get() = _state.value.supportedCodecs
    val bitrateMbps: Int get() = _state.value.bitrateMbps
    val framePacingMode: VideoDecoder.FramePacingMode get() = _state.value.framePacingMode
    val audioMuted: Boolean get() = _state.value.audioMuted
    val backgroundMuted: Boolean get() = _state.value.backgroundMuted
    val effectiveAudioMuted: Boolean get() = _state.value.effectiveAudioMuted
    val canControl: Boolean get() = _state.value.canControl
    val hdr: Boolean get() = _state.value.hdr
    val connectionState: SessionConnectionState get() = _state.value.connectionState
    val lastError: String? get() = _state.value.lastError
    val frameWidth: Int get() = _state.value.frameWidth
    val frameHeight: Int get() = _state.value.frameHeight

    internal fun updateState(transform: (ManagedSessionSnapshot) -> ManagedSessionSnapshot) {
        _state.update(transform)
    }
}

data class ConnectSessionResult(
    val session: ManagedSession,
    val reusedExisting: Boolean
)

class SessionCoordinator(
    private val nativeAdapter: SessionNativeAdapter,
    private val videoFactory: () -> SessionVideoEngine,
    private val audioFactory: () -> SessionAudioEngine,
    private val ioExecutor: Executor = Executors.newCachedThreadPool { r ->
        Thread(r, "remoters-session-io").apply { isDaemon = true }
    },
    private val reconnectScheduler: ReconnectScheduler = DefaultReconnectScheduler()
) {
    private val lock = Any()
    private val nextId = AtomicInteger(0)
    private val nextTransferId = AtomicLong(1L)
    private val nextNoticeId = AtomicLong(1L)

    private val _sessions = MutableStateFlow<List<ManagedSession>>(emptyList())
    val sessions: StateFlow<List<ManagedSession>> = _sessions.asStateFlow()

    private val _activeSessionId = MutableStateFlow<String?>(null)
    val activeSessionId: StateFlow<String?> = _activeSessionId.asStateFlow()

    private var foregroundActive: Boolean = false
    private var foregroundSurface: Surface? = null
    private var onFrameSizeChanged: ((sessionId: String, width: Int, height: Int) -> Unit)? = null
    private var onSessionStarted: ((session: ManagedSession) -> Unit)? = null
    private var onFileBatchReceived: ((session: ManagedSession, batch: ReceivedFileBatchPayload) -> Unit)? = null
    private var onFileTransferFinished: ((sessionId: String, transferId: Long) -> Unit)? = null

    val activeSession: ManagedSession?
        get() {
            val activeId = _activeSessionId.value ?: return null
            return _sessions.value.firstOrNull { it.id == activeId }
        }

    fun getSession(sessionId: String): ManagedSession? =
        _sessions.value.firstOrNull { it.id == sessionId }

    fun setListeners(
        onFrameSizeChanged: ((sessionId: String, width: Int, height: Int) -> Unit)? = null,
        onSessionStarted: ((session: ManagedSession) -> Unit)? = null
    ) {
        synchronized(lock) {
            this.onFrameSizeChanged = onFrameSizeChanged
            this.onSessionStarted = onSessionStarted
        }
    }

    fun setFileTransferHandlers(
        onFileBatchReceived: ((session: ManagedSession, batch: ReceivedFileBatchPayload) -> Unit)? = null,
        onFileTransferFinished: ((sessionId: String, transferId: Long) -> Unit)? = null
    ) {
        synchronized(lock) {
            this.onFileBatchReceived = onFileBatchReceived
            this.onFileTransferFinished = onFileTransferFinished
        }
    }

    fun allocateTransferId(): Long = nextTransferId.getAndIncrement()

    fun sendFileBatch(
        sessionId: String,
        transferId: Long,
        entries: List<OutboundFileEntry>
    ): Boolean {
        if (entries.isEmpty()) return false
        val session = synchronized(lock) {
            _sessions.value.firstOrNull { it.id == sessionId }
        } ?: return false
        val handle = session.nativeHandle
        if (handle == 0L || !session.canControl || session.connectionState != SessionConnectionState.CONNECTED) {
            return false
        }
        val names = entries.map { it.name }
        session.outboundFileNames[transferId] = names
        session.updateState {
            it.copy(
                fileTransferProgress = FileTransferProgressState(
                    transferId = transferId,
                    fileIndex = 0,
                    fileCount = entries.size,
                    currentFileName = names.firstOrNull().orEmpty(),
                    bytesSent = 0L,
                    bytesTotal = 0L
                )
            )
        }
        val payloadJson = SessionFileTransfer.encodeOutboundEntriesJson(entries)
        val queued = nativeAdapter.sessionSendFileBatch(handle, transferId, payloadJson)
        if (!queued) {
            session.outboundFileNames.remove(transferId)
            session.updateState {
                it.copy(
                    fileTransferProgress = null,
                    fileTransferNotice = FileTransferEventNotice(
                        id = nextNoticeId.getAndIncrement(),
                        isReceived = false,
                        fileCount = entries.size,
                        totalBytes = 0L,
                        error = "Failed to start file transfer."
                    )
                )
            }
        }
        return queued
    }

    fun postFileTransferNotice(
        sessionId: String,
        isReceived: Boolean,
        fileCount: Int,
        totalBytes: Long,
        error: String? = null
    ) {
        val session = synchronized(lock) {
            _sessions.value.firstOrNull { it.id == sessionId }
        } ?: return
        session.updateState {
            it.copy(
                fileTransferNotice = FileTransferEventNotice(
                    id = nextNoticeId.getAndIncrement(),
                    isReceived = isReceived,
                    fileCount = fileCount,
                    totalBytes = totalBytes,
                    error = error
                )
            )
        }
    }

    fun clearFileTransferNotice(sessionId: String, noticeId: Long) {
        val session = synchronized(lock) {
            _sessions.value.firstOrNull { it.id == sessionId }
        } ?: return
        session.updateState { current ->
            if (current.fileTransferNotice?.id == noticeId) {
                current.copy(fileTransferNotice = null)
            } else {
                current
            }
        }
    }

    fun connectOrSwitch(request: SessionLaunchRequest): ConnectSessionResult {
        val normalizedAddress = request.address.trim()
        val normalizedCode = request.code.filterNot { it.isWhitespace() }
        val displayTitle = request.title.trim().ifBlank { deriveSessionTitle(normalizedAddress) }

        val sessionToStart: ManagedSession
        val normalizedRequest = request.copy(
            title = displayTitle,
            address = normalizedAddress,
            code = normalizedCode
        )

        synchronized(lock) {
            val existing = _sessions.value.firstOrNull {
                it.address == normalizedAddress && it.code == normalizedCode
            }
            if (existing != null && existing.connectionState != SessionConnectionState.CLOSED) {
                switchToLocked(existing.id)
                return ConnectSessionResult(existing, reusedExisting = true)
            }
            if (existing != null) {
                closeSessionLocked(existing.id)
            }

            val video = videoFactory().apply {
                setHdr(normalizedRequest.hdr)
                setFramePacingMode(normalizedRequest.framePacingMode)
                if (normalizedRequest.maxFps > 0) {
                    setTargetFps(normalizedRequest.maxFps)
                }
            }
            val audio = audioFactory()
            val startInBackground = !foregroundActive
            audio.setMuted(startInBackground)

            val id = "session-${nextId.incrementAndGet()}"
            val created = ManagedSession(
                id = id,
                title = displayTitle,
                address = normalizedAddress,
                code = normalizedCode,
                videoDecoder = video,
                audioPlayer = audio,
                initialSnapshot = ManagedSessionSnapshot(
                    requestedWidth = normalizedRequest.width,
                    requestedHeight = normalizedRequest.height,
                    requestedMaxFps = normalizedRequest.maxFps,
                    codecPref = normalizedRequest.codecPref,
                    supportedCodecs = normalizedRequest.supportedCodecs,
                    bitrateMbps = normalizedRequest.bitrateMbps,
                    framePacingMode = normalizedRequest.framePacingMode,
                    audioMuted = false,
                    backgroundMuted = startInBackground,
                    canControl = true,
                    hdr = normalizedRequest.hdr,
                    connectionState = SessionConnectionState.CONNECTING
                ),
                accountServerUrl = normalizedRequest.accountServerUrl?.trim()?.ifBlank { null },
                authToken = normalizedRequest.authToken?.trim()?.ifBlank { null },
                deviceId = normalizedRequest.deviceId?.trim()?.ifBlank { null }
            )
            video.setOnOutputFormatChangedListener { decodedW, decodedH ->
                if (created.closedLocally.get() || decodedW <= 0 || decodedH <= 0) return@setOnOutputFormatChangedListener
                if (decodedW != created.frameWidth || decodedH != created.frameHeight) {
                    created.updateState { it.copy(frameWidth = decodedW, frameHeight = decodedH) }
                    val listener = synchronized(lock) { onFrameSizeChanged }
                    listener?.invoke(created.id, decodedW, decodedH)
                }
            }

            // Background any previously active session without disconnecting it
            val previous = activeSessionLocked()
            if (previous != null) {
                demoteToBackgroundLocked(previous)
            }

            _sessions.value = _sessions.value + created
            _activeSessionId.value = created.id

            if (foregroundActive) {
                promoteToForegroundLocked(created, foregroundSurface)
            }
            sessionToStart = created
        }

        if ((normalizedAddress.isBlank() && !normalizedRequest.hasRelayFallback) || normalizedCode.isBlank()) {
            sessionToStart.updateState {
                it.copy(
                    connectionState = SessionConnectionState.CLOSED,
                    lastError = "Missing host address or pairing code."
                )
            }
            return ConnectSessionResult(sessionToStart, reusedExisting = false)
        }

        startNativeSessionAsync(
            session = sessionToStart,
            request = normalizedRequest,
            expectedGeneration = sessionToStart.sessionGeneration.get(),
            oldHandleToStop = 0L
        )

        return ConnectSessionResult(sessionToStart, reusedExisting = false)
    }

    fun reconfigureStream(
        sessionId: String,
        width: Int,
        height: Int,
        maxFps: Int
    ): Boolean {
        return restartSessionLocked(
            sessionId = sessionId,
            width = width,
            height = height,
            maxFps = maxFps,
            forceReconnect = false,
            autoReconnectAttempt = 0
        )
    }

    fun reconnectSession(sessionId: String): Boolean {
        val session = synchronized(lock) {
            _sessions.value.firstOrNull { it.id == sessionId }
        } ?: return false
        return restartSessionLocked(
            sessionId = sessionId,
            width = session.requestedWidth,
            height = session.requestedHeight,
            maxFps = session.requestedMaxFps,
            forceReconnect = true,
            autoReconnectAttempt = 0
        )
    }

    fun retryReconnectNow(sessionId: String): Boolean {
        val (session, attempt) = synchronized(lock) {
            val s = _sessions.value.firstOrNull { it.id == sessionId } ?: return false
            val currentAttempt = s.state.value.reconnectAttempt.coerceAtLeast(1)
            s to currentAttempt
        }
        return restartSessionLocked(
            sessionId = sessionId,
            width = session.requestedWidth,
            height = session.requestedHeight,
            maxFps = session.requestedMaxFps,
            forceReconnect = true,
            autoReconnectAttempt = attempt
        )
    }

    private fun restartSessionLocked(
        sessionId: String,
        width: Int,
        height: Int,
        maxFps: Int,
        forceReconnect: Boolean,
        autoReconnectAttempt: Int
    ): Boolean {
        val target: ManagedSession
        val oldHandle: Long
        val newGeneration: Int
        val reconfigRequest: SessionLaunchRequest

        synchronized(lock) {
            val session = _sessions.value.firstOrNull { it.id == sessionId } ?: return false
            if (session.closedLocally.get()) return false
            if (!forceReconnect &&
                session.requestedWidth == width &&
                session.requestedHeight == height &&
                session.requestedMaxFps == maxFps &&
                session.connectionState != SessionConnectionState.CLOSED
            ) {
                return false
            }

            session.cancelPendingReconnect()
            newGeneration = session.sessionGeneration.incrementAndGet()
            oldHandle = session.nativeHandle
            session.lastContainerWidth = 0
            session.lastContainerHeight = 0

            val snapshot = session.state.value
            reconfigRequest = SessionLaunchRequest(
                title = session.title,
                address = session.address,
                code = session.code,
                width = width,
                height = height,
                codecPref = snapshot.codecPref,
                supportedCodecs = snapshot.supportedCodecs,
                hdr = snapshot.hdr,
                maxFps = maxFps,
                bitrateMbps = snapshot.bitrateMbps,
                framePacingMode = snapshot.framePacingMode,
                accountServerUrl = session.accountServerUrl,
                authToken = session.authToken,
                deviceId = session.deviceId
            )

            val nextState = if (autoReconnectAttempt > 0) {
                SessionConnectionState.RECONNECTING
            } else {
                SessionConnectionState.CONNECTING
            }
            session.updateState {
                it.copy(
                    nativeHandle = 0L,
                    requestedWidth = width,
                    requestedHeight = height,
                    requestedMaxFps = maxFps,
                    connectionState = nextState,
                    reconnectAttempt = autoReconnectAttempt,
                    reconnectMaxAttempts = ReconnectPolicy.MAX_ATTEMPTS,
                    lastError = if (autoReconnectAttempt > 0) it.lastError else null,
                    frameWidth = 0,
                    frameHeight = 0,
                    fileTransferProgress = null
                )
            }
            if (oldHandle != 0L) {
                nativeAdapter.sessionReleaseAll(oldHandle)
                nativeAdapter.sessionSetAudioMuted(oldHandle, true)
            }
            target = session
        }

        startNativeSessionAsync(
            session = target,
            request = reconfigRequest,
            expectedGeneration = newGeneration,
            oldHandleToStop = oldHandle
        )
        return true
    }

    private fun startNativeSessionAsync(
        session: ManagedSession,
        request: SessionLaunchRequest,
        expectedGeneration: Int,
        oldHandleToStop: Long
    ) {
        val callback = createSessionCallback(session, expectedGeneration)
        ioExecutor.execute {
            if (oldHandleToStop != 0L) {
                runCatching { nativeAdapter.sessionStop(oldHandleToStop) }
            }
            if (session.closedLocally.get() || session.sessionGeneration.get() != expectedGeneration) {
                return@execute
            }

            val supportedCodecs = if (request.supportedCodecs >= 0) {
                request.supportedCodecs
            } else {
                nativeAdapter.probeSupportedCodecsMask()
            }
            val handle = runCatching {
                nativeAdapter.sessionStart(request, supportedCodecs, callback)
            }.getOrElse { err ->
                if (!session.closedLocally.get() && session.sessionGeneration.get() == expectedGeneration) {
                    session.updateState {
                        it.copy(
                            connectionState = SessionConnectionState.CLOSED,
                            lastError = err.message ?: "Failed to start session."
                        )
                    }
                }
                0L
            }

            if (handle == 0L) return@execute

            var shouldStopImmediately = false
            var startedListener: ((ManagedSession) -> Unit)? = null
            synchronized(lock) {
                if (session.closedLocally.get() ||
                    session.sessionGeneration.get() != expectedGeneration ||
                    _sessions.value.none { it.id == session.id }
                ) {
                    shouldStopImmediately = true
                } else {
                    session.updateState { it.copy(nativeHandle = handle) }
                    nativeAdapter.sessionSetAudioMuted(handle, session.effectiveAudioMuted)
                    if (session.id == _activeSessionId.value) {
                        startedListener = onSessionStarted
                    }
                }
            }

            if (shouldStopImmediately) {
                nativeAdapter.sessionStop(handle)
            } else {
                startedListener?.invoke(session)
            }
        }
    }

    fun switchTo(sessionId: String): Boolean {
        synchronized(lock) {
            return switchToLocked(sessionId)
        }
    }

    private fun switchToLocked(sessionId: String): Boolean {
        val target = _sessions.value.firstOrNull { it.id == sessionId } ?: return false
        val previous = activeSessionLocked()
        if (previous != null && previous.id != target.id) {
            demoteToBackgroundLocked(previous)
        }
        _activeSessionId.value = target.id
        if (foregroundActive) {
            promoteToForegroundLocked(target, foregroundSurface)
        } else {
            demoteToBackgroundLocked(target)
        }
        return true
    }

    fun attachForeground(surface: Surface?) {
        synchronized(lock) {
            foregroundActive = true
            foregroundSurface = surface
            val active = activeSessionLocked()
            for (session in _sessions.value) {
                if (session.id == active?.id) {
                    promoteToForegroundLocked(session, surface)
                } else {
                    demoteToBackgroundLocked(session)
                }
            }
        }
    }

    fun updateForegroundSurface(surface: Surface?) {
        synchronized(lock) {
            foregroundSurface = surface
            if (!foregroundActive) return
            val active = activeSessionLocked() ?: return
            active.videoDecoder.setSurface(surface)
        }
    }

    fun detachForeground() {
        synchronized(lock) {
            foregroundActive = false
            foregroundSurface = null
            for (session in _sessions.value) {
                demoteToBackgroundLocked(session)
            }
        }
    }

    fun closeSession(sessionId: String): String? {
        synchronized(lock) {
            return closeSessionLocked(sessionId)
        }
    }

    private fun closeSessionLocked(sessionId: String): String? {
        val list = _sessions.value
        val index = list.indexOfFirst { it.id == sessionId }
        if (index < 0) return _activeSessionId.value

        val removed = list[index]
        removed.closedLocally.set(true)
        removed.cancelPendingReconnect()
        val remaining = list.filterNot { it.id == sessionId }
        _sessions.value = remaining

        val handle = removed.nativeHandle
        removed.updateState {
            it.copy(
                nativeHandle = 0L,
                connectionState = SessionConnectionState.CLOSED,
                backgroundMuted = true
            )
        }
        removed.videoDecoder.setSurface(null)
        removed.audioPlayer.setMuted(true)
        if (handle != 0L) {
            nativeAdapter.sessionReleaseAll(handle)
            nativeAdapter.sessionSetAudioMuted(handle, true)
            ioExecutor.execute { nativeAdapter.sessionStop(handle) }
        }
        removed.videoDecoder.release()
        removed.audioPlayer.release()

        val wasActive = _activeSessionId.value == sessionId
        val nextActiveId = if (!wasActive) {
            _activeSessionId.value
        } else if (remaining.isEmpty()) {
            null
        } else {
            remaining[index.coerceAtMost(remaining.lastIndex)].id
        }
        _activeSessionId.value = nextActiveId

        if (wasActive && nextActiveId != null) {
            val nextSession = remaining.firstOrNull { it.id == nextActiveId }
            if (nextSession != null) {
                if (foregroundActive) {
                    promoteToForegroundLocked(nextSession, foregroundSurface)
                } else {
                    demoteToBackgroundLocked(nextSession)
                }
            }
        }
        return nextActiveId
    }

    fun setAudioMuted(sessionId: String, muted: Boolean) {
        synchronized(lock) {
            val session = _sessions.value.firstOrNull { it.id == sessionId } ?: return
            session.updateState { it.copy(audioMuted = muted) }
            val effectiveMuted = session.effectiveAudioMuted
            session.audioPlayer.setMuted(effectiveMuted)
            val handle = session.nativeHandle
            if (handle != 0L) {
                nativeAdapter.sessionSetAudioMuted(handle, effectiveMuted)
            }
        }
    }

    fun setBitrate(sessionId: String, bitrateMbps: Int) {
        synchronized(lock) {
            val session = _sessions.value.firstOrNull { it.id == sessionId } ?: return
            session.updateState { it.copy(bitrateMbps = bitrateMbps) }
            val handle = session.nativeHandle
            if (handle != 0L) {
                nativeAdapter.sessionSetBitrate(handle, bitrateMbps)
            }
        }
    }

    fun setFramePacingMode(sessionId: String, mode: VideoDecoder.FramePacingMode) {
        synchronized(lock) {
            val session = _sessions.value.firstOrNull { it.id == sessionId } ?: return
            session.updateState { it.copy(framePacingMode = mode) }
            session.videoDecoder.setFramePacingMode(mode)
        }
    }

    fun releaseActiveInputs() {
        val handle = activeSession?.nativeHandle ?: 0L
        if (handle != 0L) {
            nativeAdapter.sessionReleaseAll(handle)
        }
    }

    fun sendPointerMove(x: Int, y: Int) {
        val session = activeSession ?: return
        val handle = session.nativeHandle
        if (handle != 0L && session.canControl) {
            nativeAdapter.sessionSendPointerMove(handle, x, y)
        }
    }

    fun sendPointerButton(x: Int, y: Int, button: Int, down: Boolean) {
        val session = activeSession ?: return
        val handle = session.nativeHandle
        if (handle != 0L && session.canControl) {
            nativeAdapter.sessionSendPointerButton(handle, x, y, button, down)
        }
    }

    fun sendScroll(x: Int, y: Int, vertical: Int, horizontal: Int) {
        val session = activeSession ?: return
        val handle = session.nativeHandle
        if (handle != 0L && session.canControl) {
            nativeAdapter.sessionSendScroll(handle, x, y, vertical, horizontal)
        }
    }

    fun sendKey(vkCode: Int, down: Boolean) {
        val session = activeSession ?: return
        val handle = session.nativeHandle
        if (handle != 0L && session.canControl) {
            nativeAdapter.sessionSendKey(handle, vkCode, down)
        }
    }

    fun sendGamepad(
        slot: Int,
        connected: Boolean,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int
    ) {
        val session = activeSession ?: return
        val handle = session.nativeHandle
        if (handle != 0L && session.canControl) {
            nativeAdapter.sessionSendGamepad(handle, slot, connected, buttons, lt, rt, lx, ly, rx, ry)
        }
    }

    private fun activeSessionLocked(): ManagedSession? {
        val activeId = _activeSessionId.value ?: return null
        return _sessions.value.firstOrNull { it.id == activeId }
    }

    private fun promoteToForegroundLocked(session: ManagedSession, surface: Surface?) {
        session.updateState { it.copy(backgroundMuted = false) }
        session.videoDecoder.setSurface(surface)
        val effectiveMuted = session.effectiveAudioMuted
        session.audioPlayer.setMuted(effectiveMuted)
        val handle = session.nativeHandle
        if (handle != 0L) {
            nativeAdapter.sessionSetAudioMuted(handle, effectiveMuted)
        }
    }

    private fun demoteToBackgroundLocked(session: ManagedSession) {
        val handle = session.nativeHandle
        if (handle != 0L) {
            nativeAdapter.sessionReleaseAll(handle)
            nativeAdapter.sessionSetAudioMuted(handle, true)
        }
        session.updateState { it.copy(backgroundMuted = true) }
        session.videoDecoder.setSurface(null)
        session.audioPlayer.setMuted(true)
    }

    private fun createSessionCallback(
        session: ManagedSession,
        expectedGeneration: Int
    ): SessionCallback {
        fun isStale(): Boolean =
            session.closedLocally.get() || session.sessionGeneration.get() != expectedGeneration

        return object : SessionCallback {
            override fun onReady(viewOnly: Boolean, hdr: Boolean) {
                if (isStale()) return
                session.hasBeenConnected.set(true)
                session.cancelPendingReconnect()
                session.videoDecoder.setHdr(hdr)
                session.updateState {
                    it.copy(
                        connectionState = SessionConnectionState.CONNECTED,
                        canControl = !viewOnly,
                        hdr = hdr,
                        reconnectAttempt = 0,
                        lastError = null
                    )
                }
            }

            override fun onVideoFrame(
                codec: Int,
                keyframe: Boolean,
                rfiRecovery: Boolean,
                width: Int,
                height: Int,
                data: ByteArray,
                hostLatencyUs: Long
            ) {
                if (isStale()) return
                val containerChanged = width > 0 && height > 0 &&
                    (width != session.lastContainerWidth || height != session.lastContainerHeight)
                if (containerChanged) {
                    session.lastContainerWidth = width
                    session.lastContainerHeight = height
                    if (width != session.frameWidth || height != session.frameHeight) {
                        session.updateState { it.copy(frameWidth = width, frameHeight = height) }
                        val listener = synchronized(lock) { onFrameSizeChanged }
                        listener?.invoke(session.id, width, height)
                    }
                }
                session.videoDecoder.decodeFrame(codec, keyframe, width, height, data, rfiRecovery)
            }

            override fun onAudioPcm(pcm16Le: ByteArray, sampleRate: Int, channels: Int) {
                if (isStale() || session.effectiveAudioMuted) return
                session.audioPlayer.pushPcm(pcm16Le, sampleRate, channels)
            }

            override fun onStatsJson(json: String) {
                if (isStale()) return
                val parsed = JsonParsers.parseStats(json) ?: return
                if (parsed.targetFps > 0) {
                    session.videoDecoder.setTargetFps(parsed.targetFps)
                }
                val telemetry = session.videoDecoder.telemetrySnapshot()
                val decodeMs = if (telemetry.decodeMs > 0.0) {
                    telemetry.decodeMs
                } else {
                    session.videoDecoder.averageDecodeMs
                }
                session.updateState {
                    it.copy(
                        stats = parsed,
                        decodeMs = decodeMs,
                        videoTelemetry = telemetry
                    )
                }
            }

            override fun onClosed(error: String?) {
                if (isStale()) return
                val cleanError = error?.takeIf { msg -> msg.isNotBlank() }
                val shouldAutoReconnect = ReconnectPolicy.isTransientDisconnect(
                    error = cleanError,
                    wasEverConnected = session.hasBeenConnected.get(),
                    closedLocally = session.closedLocally.get()
                )
                val currentAttempt = session.state.value.reconnectAttempt
                if (shouldAutoReconnect && currentAttempt < ReconnectPolicy.MAX_ATTEMPTS) {
                    val nextAttempt = currentAttempt + 1
                    val delayMs = ReconnectPolicy.delayForAttemptMs(nextAttempt)
                    val scheduledGeneration = expectedGeneration
                    session.cancelPendingReconnect()
                    session.updateState {
                        it.copy(
                            nativeHandle = 0L,
                            connectionState = SessionConnectionState.RECONNECTING,
                            reconnectAttempt = nextAttempt,
                            reconnectMaxAttempts = ReconnectPolicy.MAX_ATTEMPTS,
                            lastError = cleanError,
                            fileTransferProgress = null
                        )
                    }
                    val task = reconnectScheduler.schedule(delayMs) {
                        if (session.closedLocally.get() ||
                            session.sessionGeneration.get() != scheduledGeneration
                        ) {
                            return@schedule
                        }
                        restartSessionLocked(
                            sessionId = session.id,
                            width = session.requestedWidth,
                            height = session.requestedHeight,
                            maxFps = session.requestedMaxFps,
                            forceReconnect = true,
                            autoReconnectAttempt = nextAttempt
                        )
                    }
                    session.pendingReconnectTask.set(task)
                } else {
                    session.cancelPendingReconnect()
                    session.updateState {
                        it.copy(
                            connectionState = SessionConnectionState.CLOSED,
                            reconnectAttempt = 0,
                            lastError = cleanError,
                            fileTransferProgress = null
                        )
                    }
                }
            }

            override fun onFileTransferProgress(
                transferId: Long,
                fileIndex: Int,
                fileCount: Int,
                bytesSent: Long,
                bytesTotal: Long
            ) {
                if (isStale()) return
                val names = session.outboundFileNames[transferId].orEmpty()
                val currentName = names.getOrNull(fileIndex).orEmpty()
                session.updateState {
                    it.copy(
                        fileTransferProgress = FileTransferProgressState(
                            transferId = transferId,
                            fileIndex = fileIndex,
                            fileCount = fileCount.coerceAtLeast(1),
                            currentFileName = currentName,
                            bytesSent = bytesSent.coerceAtLeast(0L),
                            bytesTotal = bytesTotal.coerceAtLeast(0L)
                        )
                    )
                }
            }

            override fun onFileTransferCompleted(
                transferId: Long,
                totalBytes: Long,
                error: String?
            ) {
                val names = session.outboundFileNames.remove(transferId)
                val finishedHandler = synchronized(lock) { onFileTransferFinished }
                finishedHandler?.invoke(session.id, transferId)
                if (isStale()) return
                val fileCount = names?.size ?: 1
                session.updateState { current ->
                    val nextProgress = if (current.fileTransferProgress?.transferId == transferId) {
                        null
                    } else {
                        current.fileTransferProgress
                    }
                    current.copy(
                        fileTransferProgress = nextProgress,
                        fileTransferNotice = FileTransferEventNotice(
                            id = nextNoticeId.getAndIncrement(),
                            isReceived = false,
                            fileCount = fileCount,
                            totalBytes = totalBytes.coerceAtLeast(0L),
                            error = error?.takeIf { msg -> msg.isNotBlank() }
                        )
                    )
                }
            }

            override fun onFileBatchReceivedJson(json: String) {
                if (isStale()) return
                val batch = SessionFileTransfer.parseReceivedBatchJson(json) ?: return
                val handler = synchronized(lock) { onFileBatchReceived }
                if (handler != null) {
                    ioExecutor.execute {
                        handler.invoke(session, batch)
                    }
                } else {
                    postFileTransferNotice(
                        sessionId = session.id,
                        isReceived = true,
                        fileCount = batch.files.size,
                        totalBytes = batch.totalBytes
                    )
                }
            }
        }
    }

    companion object {
        internal fun deriveSessionTitle(address: String): String {
            val trimmed = address.trim()
            if (trimmed.isEmpty()) return "Host"
            val withoutScheme = trimmed.substringAfter("://")
            val hostOnly = if (withoutScheme.startsWith("[")) {
                withoutScheme.substringBefore("]") + "]"
            } else {
                withoutScheme.substringBefore(":")
            }
            return hostOnly.ifBlank { trimmed }
        }
    }
}

object SessionManager {
    private val fileIoExecutor: Executor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "remoters-file-io").apply { isDaemon = true }
    }
    private val appContextInitialized = AtomicBoolean(false)

    private val coordinator = SessionCoordinator(
        nativeAdapter = AndroidNativeAdapter(),
        videoFactory = { AndroidVideoEngine() },
        audioFactory = { AndroidAudioEngine() }
    )

    val sessions: StateFlow<List<ManagedSession>> get() = coordinator.sessions
    val activeSessionId: StateFlow<String?> get() = coordinator.activeSessionId
    val activeSession: ManagedSession? get() = coordinator.activeSession

    fun initAppContext(context: Context) {
        val appCtx = context.applicationContext
        if (!appContextInitialized.compareAndSet(false, true)) return
        val stagingDir = SessionFileTransfer.incomingStagingDir(appCtx)
        runCatching { NativeBridge.setFileStagingDir(stagingDir.absolutePath) }
        coordinator.setFileTransferHandlers(
            onFileBatchReceived = { session, batch ->
                val result = SessionFileTransfer.exportReceivedBatchToDownloads(appCtx, batch)
                result.onSuccess { count ->
                    coordinator.postFileTransferNotice(
                        sessionId = session.id,
                        isReceived = true,
                        fileCount = count.coerceAtLeast(batch.files.size),
                        totalBytes = batch.totalBytes
                    )
                }.onFailure { err ->
                    coordinator.postFileTransferNotice(
                        sessionId = session.id,
                        isReceived = true,
                        fileCount = batch.files.size,
                        totalBytes = 0L,
                        error = err.message ?: "Failed to save received files."
                    )
                }
            },
            onFileTransferFinished = { _, transferId ->
                fileIoExecutor.execute {
                    SessionFileTransfer.cleanupOutboundStaging(appCtx, transferId)
                }
            }
        )
    }

    fun sendFilesFromUris(context: Context, sessionId: String, uris: List<Uri>) {
        if (uris.isEmpty()) return
        val appCtx = context.applicationContext
        val transferId = coordinator.allocateTransferId()
        fileIoExecutor.execute {
            val staged = SessionFileTransfer.stageOutboundUris(appCtx, transferId, uris)
            staged.onSuccess { entries ->
                val started = coordinator.sendFileBatch(sessionId, transferId, entries)
                if (!started) {
                    SessionFileTransfer.cleanupOutboundStaging(appCtx, transferId)
                }
            }.onFailure { err ->
                SessionFileTransfer.cleanupOutboundStaging(appCtx, transferId)
                coordinator.postFileTransferNotice(
                    sessionId = sessionId,
                    isReceived = false,
                    fileCount = uris.size,
                    totalBytes = 0L,
                    error = err.message ?: "Failed to prepare selected files."
                )
            }
        }
    }

    fun clearFileTransferNotice(sessionId: String, noticeId: Long) =
        coordinator.clearFileTransferNotice(sessionId, noticeId)

    fun getSession(sessionId: String): ManagedSession? = coordinator.getSession(sessionId)

    fun setListeners(
        onFrameSizeChanged: ((sessionId: String, width: Int, height: Int) -> Unit)? = null,
        onSessionStarted: ((session: ManagedSession) -> Unit)? = null
    ) = coordinator.setListeners(onFrameSizeChanged, onSessionStarted)

    fun connectOrSwitch(request: SessionLaunchRequest): ConnectSessionResult =
        coordinator.connectOrSwitch(request)

    fun switchTo(sessionId: String): Boolean = coordinator.switchTo(sessionId)

    fun attachForeground(surface: Surface?) = coordinator.attachForeground(surface)

    fun updateForegroundSurface(surface: Surface?) = coordinator.updateForegroundSurface(surface)

    fun detachForeground() = coordinator.detachForeground()

    fun closeSession(sessionId: String): String? = coordinator.closeSession(sessionId)

    fun setAudioMuted(sessionId: String, muted: Boolean) =
        coordinator.setAudioMuted(sessionId, muted)

    fun setBitrate(sessionId: String, bitrateMbps: Int) =
        coordinator.setBitrate(sessionId, bitrateMbps)

    fun setFramePacingMode(sessionId: String, mode: VideoDecoder.FramePacingMode) =
        coordinator.setFramePacingMode(sessionId, mode)

    fun reconfigureStream(sessionId: String, width: Int, height: Int, maxFps: Int): Boolean =
        coordinator.reconfigureStream(sessionId, width, height, maxFps)

    fun reconnectSession(sessionId: String): Boolean =
        coordinator.reconnectSession(sessionId)

    fun retryReconnectNow(sessionId: String): Boolean =
        coordinator.retryReconnectNow(sessionId)

    fun releaseActiveInputs() = coordinator.releaseActiveInputs()

    fun sendPointerMove(x: Int, y: Int) = coordinator.sendPointerMove(x, y)

    fun sendPointerButton(x: Int, y: Int, button: Int, down: Boolean) =
        coordinator.sendPointerButton(x, y, button, down)

    fun sendScroll(x: Int, y: Int, vertical: Int, horizontal: Int) =
        coordinator.sendScroll(x, y, vertical, horizontal)

    fun sendKey(vkCode: Int, down: Boolean) = coordinator.sendKey(vkCode, down)

    fun sendGamepad(
        slot: Int,
        connected: Boolean,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int
    ) = coordinator.sendGamepad(slot, connected, buttons, lt, rt, lx, ly, rx, ry)
}
