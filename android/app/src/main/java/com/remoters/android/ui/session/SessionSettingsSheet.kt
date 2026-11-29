package com.remoters.android.ui.session

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Home
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.UploadFile
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.input.InputMode
import com.remoters.android.ui.NativeDisplaySize
import com.remoters.android.ui.RemotersColors
import com.remoters.android.ui.ResolutionChoice
import com.remoters.android.ui.StreamStats
import com.remoters.android.video.VideoDecoder

@Composable
internal fun SessionSettingsSheet(
    viewOnly: Boolean,
    hdrActive: Boolean,
    muted: Boolean,
    inputMode: InputMode,
    nativeDisplaySize: NativeDisplaySize,
    selectedResolution: ResolutionChoice,
    selectedMaxFps: Int,
    selectedBitrateMbps: Int,
    framePacingMode: VideoDecoder.FramePacingMode,
    stats: StreamStats,
    decodeMs: Double,
    videoTelemetry: VideoDecoder.VideoTelemetrySnapshot = VideoDecoder.VideoTelemetrySnapshot(),
    effectiveE2eMs: Double = stats.e2eMs,
    effectiveE2eP95Ms: Double = stats.e2eP95Ms,
    effectiveJitterMs: Double = stats.jitterMs,
    gamepadCount: Int,
    fileTransferInProgress: Boolean = false,
    onCollapse: () -> Unit,
    onToggleMute: () -> Unit,
    onToggleKeyboard: () -> Unit,
    onSendFiles: () -> Unit = {},
    onSelectInputMode: (InputMode) -> Unit,
    onSelectResolution: (ResolutionChoice) -> Unit,
    onSelectMaxFps: (Int) -> Unit,
    onSelectBitrate: (Int) -> Unit,
    onSelectFramePacing: (VideoDecoder.FramePacingMode) -> Unit,
    onGoHome: () -> Unit,
    onDisconnect: () -> Unit,
    modifier: Modifier = Modifier
) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = RemotersColors.SessionGlassPanel,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 10.dp,
        modifier = modifier.widthIn(min = 304.dp, max = 360.dp)
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                val showHdr = stats.hdr || hdrActive
                Text(
                    text = if (stats.width > 0) {
                        buildString {
                            append("${stats.codec} / ${stats.width}×${stats.height}")
                            if (showHdr) append(" / HDR")
                            append(if (stats.udpVideoActive) " / UDP" else " / QUIC")
                        }
                    } else {
                        stringResource(R.string.session_telemetry_title)
                    },
                    fontSize = 12.sp,
                    fontFamily = if (stats.width > 0) FontFamily.Monospace else FontFamily.Default,
                    fontWeight = FontWeight.SemiBold,
                    color = RemotersColors.SessionGlassInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f)
                )
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClick = onCollapse),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Close,
                        contentDescription = stringResource(R.string.cd_collapse),
                        tint = RemotersColors.SessionGlassMuted,
                        modifier = Modifier.size(18.dp)
                    )
                }
            }

            Column(
                modifier = Modifier
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(6.dp))
                    .background(RemotersColors.SessionGlassInset)
                    .border(1.dp, RemotersColors.SessionGlassDivider, RoundedCornerShape(6.dp))
                    .padding(horizontal = 10.dp, vertical = 7.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                SessionTelemetryRows(
                    stats = stats,
                    decodeMs = decodeMs,
                    videoTelemetry = videoTelemetry,
                    effectiveE2eMs = effectiveE2eMs,
                    effectiveE2eP95Ms = effectiveE2eP95Ms,
                    effectiveJitterMs = effectiveJitterMs,
                    gamepadCount = gamepadCount
                )
            }

            HorizontalDivider(thickness = 1.dp, color = RemotersColors.SessionGlassDivider)

            if (!viewOnly) {
                OptionGroup(label = stringResource(R.string.session_input_mode_label)) {
                    SegmentedOptionRow(
                        options = listOf(
                            InputMode.TOUCH to stringResource(R.string.input_mode_touch),
                            InputMode.MOUSE to stringResource(R.string.input_mode_mouse)
                        ),
                        selected = inputMode,
                        onSelect = onSelectInputMode
                    )
                    if (inputMode == InputMode.MOUSE) {
                        Text(
                            text = stringResource(R.string.mouse_mode_hint),
                            fontSize = 10.sp,
                            color = RemotersColors.SessionGlassSubtle
                        )
                    }
                }
            }

            OptionGroup(
                label = "${stringResource(R.string.quality_display_resolution)} (${nativeDisplaySize.width}×${nativeDisplaySize.height})"
            ) {
                SegmentedOptionRow(
                    options = listOf(
                        ResolutionChoice.Native to stringResource(R.string.opt_native_short),
                        ResolutionChoice.Auto to stringResource(R.string.opt_auto),
                        ResolutionChoice.Fhd to stringResource(R.string.opt_1080p),
                        ResolutionChoice.Qhd to stringResource(R.string.opt_1440p)
                    ),
                    selected = selectedResolution,
                    onSelect = onSelectResolution
                )
            }

            OptionGroup(label = stringResource(R.string.quality_max_fps)) {
                SegmentedOptionRow(
                    options = listOf(
                        0 to stringResource(R.string.opt_auto),
                        60 to "60",
                        90 to "90",
                        120 to "120"
                    ),
                    selected = selectedMaxFps,
                    onSelect = onSelectMaxFps
                )
            }

            OptionGroup(label = stringResource(R.string.session_bitrate_target)) {
                SegmentedOptionRow(
                    options = listOf(
                        0 to stringResource(R.string.opt_auto),
                        25 to "25",
                        50 to "50",
                        80 to "80",
                        100 to "100"
                    ),
                    selected = selectedBitrateMbps,
                    onSelect = onSelectBitrate
                )
            }

            OptionGroup(label = stringResource(R.string.session_frame_pacing_label)) {
                SegmentedOptionRow(
                    options = listOf(
                        VideoDecoder.FramePacingMode.LOWEST_LATENCY to stringResource(R.string.opt_low_latency),
                        VideoDecoder.FramePacingMode.BALANCED to stringResource(R.string.opt_balanced)
                    ),
                    selected = framePacingMode,
                    onSelect = onSelectFramePacing
                )
            }

            if (!viewOnly) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.SessionGlassSurface,
                    border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(enabled = !fileTransferInProgress, onClick = onSendFiles)
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally)
                    ) {
                        if (fileTransferInProgress) {
                            CircularProgressIndicator(
                                color = RemotersColors.Accent,
                                strokeWidth = 2.dp,
                                modifier = Modifier.size(15.dp)
                            )
                            Text(
                                text = stringResource(R.string.action_sending_files),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = RemotersColors.SessionGlassInk,
                                maxLines = 1
                            )
                        } else {
                            Icon(
                                imageVector = Icons.Rounded.UploadFile,
                                contentDescription = null,
                                tint = RemotersColors.SessionGlassInk,
                                modifier = Modifier.size(16.dp)
                            )
                            Text(
                                text = stringResource(R.string.action_send_files),
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = RemotersColors.SessionGlassInk,
                                maxLines = 1
                            )
                        }
                    }
                }
            }

            HorizontalDivider(thickness = 1.dp, color = RemotersColors.SessionGlassDivider)

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    DarkGlassIconButton(
                        icon = if (muted) {
                            Icons.AutoMirrored.Rounded.VolumeOff
                        } else {
                            Icons.AutoMirrored.Rounded.VolumeUp
                        },
                        contentDescription = if (muted) {
                            stringResource(R.string.cd_unmute)
                        } else {
                            stringResource(R.string.cd_mute)
                        },
                        tint = if (muted) Color(0xFFFF6B6B) else RemotersColors.SessionGlassInk,
                        onClick = onToggleMute
                    )
                    if (!viewOnly) {
                        DarkGlassIconButton(
                            icon = Icons.Rounded.Keyboard,
                            contentDescription = stringResource(R.string.cd_keyboard),
                            tint = RemotersColors.SessionGlassInk,
                            onClick = onToggleKeyboard
                        )
                    }
                    DarkGlassIconButton(
                        icon = Icons.Rounded.Home,
                        contentDescription = stringResource(R.string.cd_home),
                        tint = RemotersColors.SessionGlassInk,
                        onClick = onGoHome
                    )
                }

                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.Danger.copy(alpha = 0.14f),
                    border = BorderStroke(1.dp, RemotersColors.Danger.copy(alpha = 0.50f)),
                    shadowElevation = 0.dp,
                    modifier = Modifier
                        .height(40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onDisconnect)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 14.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = stringResource(R.string.action_disconnect),
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = Color(0xFFFF6B6B),
                            maxLines = 1
                        )
                    }
                }
            }
            }
        }
    }
}

@Composable
private fun OptionGroup(
    label: String,
    content: @Composable () -> Unit
) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            text = label,
            fontSize = 11.sp,
            fontWeight = FontWeight.Medium,
            color = RemotersColors.SessionGlassMuted
        )
        content()
    }
}

@Composable
private fun DarkGlassIconButton(
    icon: ImageVector,
    contentDescription: String,
    tint: Color,
    onClick: () -> Unit
) {
    Box(
        modifier = Modifier
            .height(40.dp)
            .widthIn(min = 42.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(RemotersColors.SessionGlassSurface)
            .border(1.dp, RemotersColors.SessionGlassBorder, RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 11.dp),
        contentAlignment = Alignment.Center
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = tint,
            modifier = Modifier.size(18.dp)
        )
    }
}

@Composable
private fun <T> SegmentedOptionRow(
    options: List<Pair<T, String>>,
    selected: T,
    onSelect: (T) -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(4.dp)
    ) {
        options.forEach { (value, label) ->
            val active = selected == value
            Box(
                contentAlignment = Alignment.Center,
                modifier = Modifier
                    .weight(1f)
                    .height(36.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .background(if (active) RemotersColors.Accent else RemotersColors.SessionGlassSurface)
                    .border(
                        width = 1.dp,
                        color = if (active) RemotersColors.Accent else RemotersColors.SessionGlassDivider,
                        shape = RoundedCornerShape(6.dp)
                    )
                    .clickable { onSelect(value) }
                    .padding(horizontal = 3.dp)
            ) {
                Text(
                    text = label,
                    fontSize = 11.sp,
                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                    color = if (active) Color.White else RemotersColors.SessionGlassInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }
    }
}
