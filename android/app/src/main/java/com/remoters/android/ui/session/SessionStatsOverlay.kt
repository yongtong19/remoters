package com.remoters.android.ui.session

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Mouse
import androidx.compose.material.icons.rounded.UploadFile
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.session.FileTransferEventNotice
import com.remoters.android.session.FileTransferProgressState
import com.remoters.android.ui.RemotersColors
import com.remoters.android.ui.StreamStats
import com.remoters.android.video.VideoDecoder
import java.util.Locale
import kotlin.math.roundToInt

@Composable
internal fun ConnectingOverlayCard(
    modifier: Modifier = Modifier,
    onCancel: (() -> Unit)? = null
) {
    Surface(
        modifier = modifier.padding(16.dp),
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlass,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 6.dp
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            CircularProgressIndicator(
                color = RemotersColors.Accent,
                strokeWidth = 2.dp,
                modifier = Modifier.size(16.dp)
            )
            Text(
                text = stringResource(R.string.session_connecting),
                fontSize = 13.sp,
                fontWeight = FontWeight.Medium,
                color = RemotersColors.SessionGlassInk
            )
            if (onCancel != null) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.SessionGlassSurface,
                    border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .height(38.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onCancel)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = stringResource(R.string.action_cancel),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = RemotersColors.SessionGlassInk
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun ReconnectingOverlayCard(
    attempt: Int,
    maxAttempts: Int,
    onRetryNow: () -> Unit,
    onCancel: () -> Unit,
    modifier: Modifier = Modifier
) {
    Surface(
        modifier = modifier
            .widthIn(max = 380.dp)
            .padding(16.dp),
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 10.dp
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                CircularProgressIndicator(
                    color = RemotersColors.Connecting,
                    strokeWidth = 2.dp,
                    modifier = Modifier.size(16.dp)
                )
                Text(
                    text = stringResource(
                        R.string.session_reconnecting_attempt,
                        attempt.coerceAtLeast(1),
                        maxAttempts.coerceAtLeast(1)
                    ),
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = RemotersColors.SessionGlassInk
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.SessionGlassSurface,
                    border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .height(38.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onCancel)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = stringResource(R.string.action_cancel),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = RemotersColors.SessionGlassInk
                        )
                    }
                }
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.Accent,
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .height(38.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onRetryNow)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 14.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = stringResource(R.string.action_retry_now),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = Color.White
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun FileTransferProgressPill(
    progress: FileTransferProgressState,
    modifier: Modifier = Modifier
) {
    Surface(
        modifier = modifier
            .widthIn(min = 210.dp, max = 300.dp)
            .padding(12.dp),
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 8.dp
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 9.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Icon(
                    imageVector = Icons.Rounded.UploadFile,
                    contentDescription = null,
                    tint = RemotersColors.Accent,
                    modifier = Modifier.size(16.dp)
                )
                Text(
                    text = if (progress.fileCount > 1) {
                        stringResource(
                            R.string.file_transfer_sending_multi,
                            progress.fileIndex + 1,
                            progress.fileCount,
                            progress.currentFileName
                        )
                    } else {
                        stringResource(R.string.file_transfer_sending_single, progress.currentFileName)
                    },
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                    color = RemotersColors.SessionGlassInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f)
                )
                Text(
                    text = "${(progress.progressFraction * 100f).roundToInt()}%",
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    color = RemotersColors.SessionGlassInk
                )
            }
            LinearProgressIndicator(
                progress = { progress.progressFraction },
                color = RemotersColors.Accent,
                trackColor = RemotersColors.SessionGlassSurface,
                modifier = Modifier
                    .fillMaxWidth()
                    .height(4.dp)
                    .clip(RoundedCornerShape(2.dp))
            )
        }
    }
}

@Composable
internal fun FileTransferNoticeBanner(
    notice: FileTransferEventNotice,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier
) {
    val isError = !notice.error.isNullOrBlank()
    val message = when {
        isError -> notice.error!!
        notice.isReceived -> stringResource(R.string.file_transfer_received_toast, notice.fileCount)
        else -> stringResource(R.string.file_transfer_sent_toast, notice.fileCount)
    }
    Surface(
        modifier = modifier
            .widthIn(max = 340.dp)
            .padding(12.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onDismiss),
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(
            width = 1.dp,
            color = if (isError) RemotersColors.Danger.copy(alpha = 0.6f) else RemotersColors.Online.copy(alpha = 0.5f)
        ),
        shadowElevation = 8.dp
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Icon(
                imageVector = if (isError) Icons.Rounded.ErrorOutline else Icons.Rounded.CheckCircle,
                contentDescription = null,
                tint = if (isError) Color(0xFFFF6B6B) else RemotersColors.Online,
                modifier = Modifier.size(16.dp)
            )
            Text(
                text = message,
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
                color = RemotersColors.SessionGlassInk,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
internal fun PointerCaptureIndicatorPill(
    onRelease: () -> Unit,
    modifier: Modifier = Modifier
) {
    Surface(
        modifier = modifier
            .padding(12.dp)
            .clip(RoundedCornerShape(20.dp))
            .clickable(onClick = onRelease),
        shape = RoundedCornerShape(20.dp),
        color = RemotersColors.SessionGlass,
        border = BorderStroke(1.dp, RemotersColors.Accent.copy(alpha = 0.65f)),
        shadowElevation = 6.dp
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Icon(
                imageVector = Icons.Rounded.Mouse,
                contentDescription = null,
                tint = RemotersColors.Accent,
                modifier = Modifier.size(14.dp)
            )
            Text(
                text = stringResource(R.string.pointer_capture_active_hint),
                fontSize = 11.sp,
                fontWeight = FontWeight.Medium,
                color = RemotersColors.SessionGlassInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
internal fun SessionEndedCard(
    errorMessage: String,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    onReconnect: (() -> Unit)? = null
) {
    Surface(
        modifier = modifier
            .widthIn(max = 360.dp)
            .padding(16.dp),
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 10.dp
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Text(
                text = stringResource(R.string.session_ended_title),
                fontSize = 14.sp,
                fontWeight = FontWeight.SemiBold,
                color = RemotersColors.SessionGlassInk
            )
            Spacer(Modifier.height(6.dp))
            Text(
                text = errorMessage,
                fontSize = 12.sp,
                color = RemotersColors.SessionGlassMuted
            )
            Spacer(Modifier.height(14.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.SessionGlassSurface,
                    border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .height(40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onClose)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 14.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = stringResource(R.string.action_close),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = RemotersColors.SessionGlassInk
                        )
                    }
                }
                if (onReconnect != null) {
                    Surface(
                        shape = RoundedCornerShape(6.dp),
                        color = RemotersColors.Accent,
                        shadowElevation = 0.dp,
                        modifier = Modifier
                            .height(40.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .clickable(onClick = onReconnect)
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 16.dp),
                            contentAlignment = Alignment.Center
                        ) {
                            Text(
                                text = stringResource(R.string.action_reconnect),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = Color.White
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun SessionTelemetryRows(
    stats: StreamStats,
    decodeMs: Double,
    videoTelemetry: VideoDecoder.VideoTelemetrySnapshot = VideoDecoder.VideoTelemetrySnapshot(),
    effectiveE2eMs: Double = stats.e2eMs,
    effectiveE2eP95Ms: Double = stats.e2eP95Ms,
    effectiveJitterMs: Double = stats.jitterMs,
    gamepadCount: Int
) {
    TelemetryRow(
        stringResource(R.string.stat_e2e_latency),
        formatLatencyWithP95(effectiveE2eMs, effectiveE2eP95Ms)
    )
    TelemetryRow(
        stringResource(R.string.stat_encode_decode),
        "${formatMs(stats.encodeMs)} / ${formatMs(decodeMs)}"
    )
    TelemetryRow(
        stringResource(R.string.stat_queue_jitter),
        formatQueueJitter(videoTelemetry.queueMs, effectiveJitterMs)
    )
    TelemetryRow(
        stringResource(R.string.stat_transport),
        formatTransportTelemetry(stats, videoTelemetry)
    )
    TelemetryRow(
        stringResource(R.string.stat_present),
        formatPresentPacing(videoTelemetry, stringResource(R.string.stat_stutters_short))
    )
    TelemetryRow(
        stringResource(R.string.stat_rtt_loss),
        "${formatMs(stats.rttMs)} / ${stats.lostPackets}"
    )
    TelemetryRow(
        stringResource(R.string.stat_drops),
        formatFrameDrops(videoTelemetry)
    )
    TelemetryRow(
        stringResource(R.string.stat_fps),
        String.format(Locale.US, "%.1f fps", stats.fps)
    )
    TelemetryRow(stringResource(R.string.stat_bitrate), formatMbps(stats.videoBps))
    TelemetryRow(
        stringResource(R.string.stat_gamepads),
        stringResource(R.string.stat_gamepads_connected, gamepadCount)
    )
}

@Composable
internal fun TelemetryRow(label: String, value: String) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = label,
            fontSize = 11.sp,
            color = RemotersColors.SessionGlassMuted
        )
        Text(
            text = value,
            fontSize = 11.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Medium,
            color = RemotersColors.SessionGlassInk
        )
    }
}

internal fun formatMs(ms: Double): String {
    if (!ms.isFinite() || ms <= 0.0) return "—"
    return when {
        ms < 1.0 -> "< 1 ms"
        ms < 10.0 -> String.format(Locale.US, "%.1f ms", ms)
        else -> "${ms.roundToInt()} ms"
    }
}

internal fun formatMsCompact(ms: Double): String {
    if (!ms.isFinite() || ms <= 0.0) return "—"
    return when {
        ms < 1.0 -> "<1"
        ms < 10.0 -> String.format(Locale.US, "%.1f", ms)
        else -> ms.roundToInt().toString()
    }
}

internal fun formatLatencyWithP95(avgMs: Double, p95Ms: Double): String {
    if (!avgMs.isFinite() || avgMs <= 0.0) return "—"
    if (!p95Ms.isFinite() || p95Ms <= 0.0) return formatMs(avgMs)
    return "${formatMsCompact(avgMs)} · p95 ${formatMsCompact(p95Ms)} ms"
}

internal fun formatQueueJitter(queueMs: Double, jitterMs: Double): String {
    val hasQueue = queueMs.isFinite() && queueMs > 0.0
    val hasJitter = jitterMs.isFinite() && jitterMs > 0.0
    if (!hasQueue && !hasJitter) return "—"
    val queueText = if (hasQueue) formatMs(queueMs) else "—"
    val jitterText = if (jitterMs.isFinite() && jitterMs >= 0.0) {
        String.format(Locale.US, "±%.1f ms", jitterMs)
    } else {
        "—"
    }
    return "$queueText · $jitterText"
}

internal fun formatFrameDrops(telemetry: VideoDecoder.VideoTelemetrySnapshot): String {
    val total = telemetry.totalDroppedFrames
    return if (total <= 0L) {
        "0"
    } else {
        "$total (Q${telemetry.droppedQueue} D${telemetry.droppedDecoder} P${telemetry.droppedPacer})"
    }
}

internal fun formatTransportTelemetry(
    stats: StreamStats,
    telemetry: VideoDecoder.VideoTelemetrySnapshot = VideoDecoder.VideoTelemetrySnapshot()
): String {
    if (stats.width <= 0 && !stats.udpVideoActive && !stats.supportsRfi && stats.fecRecoveredFrames <= 0L) {
        return "—"
    }
    return buildString {
        append(if (stats.udpVideoActive) "UDP" else "QUIC")
        val rfiCount = maxOf(stats.rfiRecoveryFrames, telemetry.rfiRecoveryFrames)
        if (rfiCount > 0L) {
            append(" · RFI $rfiCount")
        } else if (stats.supportsRfi) {
            append(" · RFI")
        }
        if (stats.fecRecoveredFrames > 0L) {
            append(" · FEC ${stats.fecRecoveredFrames}")
        }
    }
}

internal fun formatPresentPacing(
    telemetry: VideoDecoder.VideoTelemetrySnapshot,
    stuttersLabel: String = "stut"
): String {
    val hasInterval = telemetry.presentIntervalP95Ms.isFinite() && telemetry.presentIntervalP95Ms > 0.0
    val target = telemetry.jitterBufferTargetFrames.coerceAtLeast(1)
    val depth = telemetry.presentQueueDepth.coerceAtLeast(0)
    if (!hasInterval && telemetry.presentStutters <= 0L && depth == 0) {
        return "— · PQ 0/$target"
    }
    val presText = if (hasInterval) "${formatMsCompact(telemetry.presentIntervalP95Ms)} ms" else "—"
    return "$presText · ${telemetry.presentStutters} $stuttersLabel · PQ $depth/$target"
}

internal fun formatMbps(bps: Double): String {
    if (!bps.isFinite() || bps <= 0.0) return "0 Mbps"
    return String.format(Locale.US, "%.1f Mbps", bps / 1_000_000.0)
}
