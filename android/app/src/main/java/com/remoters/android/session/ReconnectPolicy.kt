package com.remoters.android.session

import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit

interface CancellableTask {
    fun cancel()
}

interface ReconnectScheduler {
    fun schedule(delayMs: Long, task: Runnable): CancellableTask
}

class DefaultReconnectScheduler : ReconnectScheduler {
    private val executor: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { r ->
        Thread(r, "remoters-reconnect-timer").apply { isDaemon = true }
    }

    override fun schedule(delayMs: Long, task: Runnable): CancellableTask {
        val future = executor.schedule(task, delayMs.coerceAtLeast(0L), TimeUnit.MILLISECONDS)
        return object : CancellableTask {
            override fun cancel() {
                future.cancel(false)
            }
        }
    }
}

object ReconnectPolicy {
    const val MAX_ATTEMPTS: Int = 3
    val BACKOFF_DELAYS_MS: LongArray = longArrayOf(1_000L, 2_000L, 4_000L)

    private val NON_TRANSIENT_MARKERS: List<String> = listOf(
        "pairing",
        "invalid code",
        "wrong code",
        "bad code",
        "unauthorized",
        "forbidden",
        "authentication failed",
        "auth failed",
        "permission denied",
        "access denied",
        "rejected",
        "approval",
        "kicked",
        "disconnected by host",
        "host stopped",
        "stopped sharing",
        "session ended by",
        "protocol version",
        "incompatible",
        "missing host address",
        "missing pairing code",
        "enter a host address"
    )

    fun delayForAttemptMs(attempt: Int): Long {
        if (attempt <= 1) return BACKOFF_DELAYS_MS.first()
        val index = (attempt - 1).coerceIn(0, BACKOFF_DELAYS_MS.lastIndex)
        return BACKOFF_DELAYS_MS[index]
    }

    fun isTransientDisconnect(
        error: String?,
        wasEverConnected: Boolean,
        closedLocally: Boolean
    ): Boolean {
        if (closedLocally || !wasEverConnected) return false
        val normalized = error?.trim()?.lowercase().orEmpty()
        if (normalized.isEmpty()) return false
        return NON_TRANSIENT_MARKERS.none { marker -> normalized.contains(marker) }
    }
}
