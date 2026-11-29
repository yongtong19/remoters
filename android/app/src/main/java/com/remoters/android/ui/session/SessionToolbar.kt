package com.remoters.android.ui.session

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Gamepad
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.Mouse
import androidx.compose.material.icons.rounded.TouchApp
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.input.InputMode
import com.remoters.android.session.ManagedSession
import com.remoters.android.session.ManagedSessionSnapshot
import com.remoters.android.session.SessionConnectionState
import com.remoters.android.ui.AddHomeTabButton
import com.remoters.android.ui.NativeDisplaySize
import com.remoters.android.ui.RemotersColors
import com.remoters.android.ui.ResolutionChoice
import com.remoters.android.ui.SessionTabPill
import com.remoters.android.video.VideoDecoder
import kotlinx.coroutines.delay
import kotlin.math.roundToInt

@Composable
internal fun SessionFloatingChrome(
    sessions: List<ManagedSession>,
    activeSessionId: String?,
    activeSnapshot: ManagedSessionSnapshot,
    nativeDisplaySize: NativeDisplaySize,
    selectedResolution: ResolutionChoice,
    pillExpanded: Boolean,
    pcKeyboardVisible: Boolean,
    gamepadCount: Int,
    inputMode: InputMode,
    onToggleExpanded: () -> Unit,
    onTogglePcKeyboard: () -> Unit,
    onSelectSession: (String) -> Unit,
    onCloseSession: (String) -> Unit,
    onGoHome: () -> Unit,
    onToggleMute: () -> Unit,
    onToggleKeyboard: () -> Unit,
    onSendFiles: () -> Unit = {},
    onSelectInputMode: (InputMode) -> Unit,
    onSelectResolution: (ResolutionChoice) -> Unit,
    onSelectMaxFps: (Int) -> Unit,
    onSelectBitrate: (Int) -> Unit,
    onSelectFramePacing: (VideoDecoder.FramePacingMode) -> Unit,
    onDisconnect: () -> Unit,
    modifier: Modifier = Modifier
) {
    val connectionState = activeSnapshot.connectionState
    val viewOnly = !activeSnapshot.canControl

    var interactionEpoch by remember { mutableIntStateOf(0) }
    var dimmed by remember { mutableStateOf(false) }

    LaunchedEffect(pillExpanded, pcKeyboardVisible, inputMode, activeSessionId, interactionEpoch) {
        if (pillExpanded || pcKeyboardVisible) {
            dimmed = false
        } else {
            dimmed = false
            delay(2500L)
            dimmed = true
        }
    }

    val pillAlpha by animateFloatAsState(
        targetValue = if (dimmed && !pillExpanded && !pcKeyboardVisible) 0.35f else 1f,
        animationSpec = tween(durationMillis = 280),
        label = "sessionPillAlpha"
    )

    Column(
        modifier = modifier
            .fillMaxWidth()
            .padding(12.dp),
        horizontalAlignment = Alignment.End
    ) {
        BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
            val compactQuickPills = pillExpanded && maxWidth < 720.dp
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .alpha(pillAlpha),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                if (pillExpanded) {
                    Surface(
                        shape = CircleShape,
                        color = RemotersColors.SessionGlass,
                        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
                        shadowElevation = 6.dp,
                        modifier = Modifier
                            .weight(1f, fill = false)
                            .padding(end = 8.dp)
                    ) {
                        Row(
                            modifier = Modifier
                                .horizontalScroll(rememberScrollState())
                                .padding(horizontal = 6.dp, vertical = 4.dp),
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            AddHomeTabButton(
                                onClick = {
                                    interactionEpoch++
                                    onGoHome()
                                },
                                darkGlass = true
                            )
                            sessions.forEach { session ->
                                SessionTabPill(
                                    session = session,
                                    selected = session.id == activeSessionId,
                                    onClick = {
                                        interactionEpoch++
                                        onSelectSession(session.id)
                                    },
                                    onClose = {
                                        interactionEpoch++
                                        onCloseSession(session.id)
                                    },
                                    darkGlass = true
                                )
                            }
                        }
                    }
                } else {
                    Spacer(Modifier.weight(1f))
                }

                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    if (!viewOnly) {
                        PcKeyboardQuickPill(
                            active = pcKeyboardVisible,
                            compact = compactQuickPills,
                            onToggle = {
                                interactionEpoch++
                                onTogglePcKeyboard()
                            }
                        )

                        InputModeQuickPill(
                            inputMode = inputMode,
                            compact = compactQuickPills,
                            onToggle = {
                                interactionEpoch++
                                val next = if (inputMode == InputMode.MOUSE) {
                                    InputMode.TOUCH
                                } else {
                                    InputMode.MOUSE
                                }
                                onSelectInputMode(next)
                            }
                        )
                    }

                    SessionStatusPill(
                        connectionState = connectionState,
                        viewOnly = viewOnly,
                        statsFps = activeSnapshot.stats.fps,
                        statsE2eMs = activeSnapshot.effectiveE2eMs,
                        gamepadCount = gamepadCount,
                        sessionCount = sessions.size,
                        onClick = {
                            interactionEpoch++
                            onToggleExpanded()
                        }
                    )
                }
            }
        }

        if (pillExpanded) {
            Spacer(Modifier.height(6.dp))
            SessionSettingsSheet(
                viewOnly = viewOnly,
                hdrActive = activeSnapshot.hdr,
                muted = activeSnapshot.audioMuted,
                inputMode = inputMode,
                nativeDisplaySize = nativeDisplaySize,
                selectedResolution = selectedResolution,
                selectedMaxFps = activeSnapshot.requestedMaxFps,
                selectedBitrateMbps = activeSnapshot.bitrateMbps,
                framePacingMode = activeSnapshot.framePacingMode,
                stats = activeSnapshot.stats,
                decodeMs = activeSnapshot.decodeMs,
                videoTelemetry = activeSnapshot.videoTelemetry,
                effectiveE2eMs = activeSnapshot.effectiveE2eMs,
                effectiveE2eP95Ms = activeSnapshot.effectiveE2eP95Ms,
                effectiveJitterMs = activeSnapshot.effectiveJitterMs,
                gamepadCount = gamepadCount,
                fileTransferInProgress = activeSnapshot.fileTransferProgress != null,
                onCollapse = onToggleExpanded,
                onToggleMute = onToggleMute,
                onToggleKeyboard = onToggleKeyboard,
                onSendFiles = onSendFiles,
                onSelectInputMode = onSelectInputMode,
                onSelectResolution = onSelectResolution,
                onSelectMaxFps = onSelectMaxFps,
                onSelectBitrate = onSelectBitrate,
                onSelectFramePacing = onSelectFramePacing,
                onGoHome = onGoHome,
                onDisconnect = onDisconnect,
                modifier = Modifier.weight(1f, fill = false)
            )
        }
    }
}

@Composable
private fun PcKeyboardQuickPill(
    active: Boolean,
    compact: Boolean = false,
    onToggle: () -> Unit
) {
    Surface(
        shape = CircleShape,
        color = if (active) RemotersColors.Accent else RemotersColors.SessionGlass,
        border = BorderStroke(
            width = 1.dp,
            color = if (active) RemotersColors.Accent else RemotersColors.SessionGlassBorder
        ),
        shadowElevation = 6.dp,
        modifier = Modifier
            .heightIn(min = 38.dp)
            .widthIn(min = 38.dp)
            .clip(CircleShape)
            .clickable(onClick = onToggle)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = if (compact) 11.dp else 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Icon(
                imageVector = Icons.Rounded.Keyboard,
                contentDescription = stringResource(R.string.cd_pc_keyboard),
                tint = if (active) Color.White else RemotersColors.SessionGlassInk,
                modifier = Modifier.size(16.dp)
            )
            if (!compact) {
                Text(
                    text = stringResource(R.string.pc_keyboard_toggle),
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

@Composable
private fun InputModeQuickPill(
    inputMode: InputMode,
    compact: Boolean = false,
    onToggle: () -> Unit
) {
    val isMouse = inputMode == InputMode.MOUSE
    Surface(
        shape = CircleShape,
        color = if (isMouse) RemotersColors.Accent else RemotersColors.SessionGlass,
        border = BorderStroke(
            width = 1.dp,
            color = if (isMouse) RemotersColors.Accent else RemotersColors.SessionGlassBorder
        ),
        shadowElevation = 6.dp,
        modifier = Modifier
            .heightIn(min = 38.dp)
            .widthIn(min = 38.dp)
            .clip(CircleShape)
            .clickable(onClick = onToggle)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = if (compact) 11.dp else 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Icon(
                imageVector = if (isMouse) Icons.Rounded.Mouse else Icons.Rounded.TouchApp,
                contentDescription = stringResource(R.string.cd_switch_input_mode),
                tint = if (isMouse) Color.White else RemotersColors.SessionGlassInk,
                modifier = Modifier.size(16.dp)
            )
            if (!compact) {
                Text(
                    text = stringResource(
                        if (isMouse) R.string.input_mode_mouse else R.string.input_mode_touch
                    ),
                    fontSize = 11.sp,
                    fontWeight = if (isMouse) FontWeight.SemiBold else FontWeight.Medium,
                    color = if (isMouse) Color.White else RemotersColors.SessionGlassInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }
    }
}

@Composable
private fun SessionStatusPill(
    connectionState: SessionConnectionState,
    viewOnly: Boolean,
    statsFps: Double,
    statsE2eMs: Double,
    gamepadCount: Int,
    sessionCount: Int,
    onClick: () -> Unit
) {
    val modeLabel = if (viewOnly) {
        stringResource(R.string.session_mode_view)
    } else {
        stringResource(R.string.session_mode_control)
    }
    val dotColor = when (connectionState) {
        SessionConnectionState.CONNECTED -> RemotersColors.Online
        SessionConnectionState.CONNECTING,
        SessionConnectionState.RECONNECTING -> RemotersColors.Connecting
        SessionConnectionState.CLOSED -> RemotersColors.Danger
    }

    Surface(
        shape = CircleShape,
        color = RemotersColors.SessionGlass,
        border = BorderStroke(1.dp, RemotersColors.SessionGlassBorder),
        shadowElevation = 6.dp,
        modifier = Modifier
            .heightIn(min = 38.dp)
            .clip(CircleShape)
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Box(
                modifier = Modifier
                    .size(7.dp)
                    .clip(CircleShape)
                    .background(dotColor)
            )
            Text(
                text = buildString {
                    append(modeLabel)
                    if (statsFps > 0.0) {
                        append(" / ${statsFps.roundToInt()} fps")
                    }
                    if (statsE2eMs > 0.0) {
                        append(" / ${statsE2eMs.roundToInt()} ms")
                    }
                },
                fontSize = 11.sp,
                fontWeight = FontWeight.Medium,
                color = RemotersColors.SessionGlassInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
            if (sessionCount > 1) {
                Surface(
                    shape = RoundedCornerShape(6.dp),
                    color = RemotersColors.Accent
                ) {
                    Text(
                        text = sessionCount.toString(),
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = Color.White,
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 1.dp)
                    )
                }
            }
            if (gamepadCount > 0) {
                Icon(
                    imageVector = Icons.Rounded.Gamepad,
                    contentDescription = stringResource(R.string.cd_controllers),
                    tint = RemotersColors.Accent,
                    modifier = Modifier.size(13.dp)
                )
                Text(
                    text = gamepadCount.toString(),
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = RemotersColors.SessionGlassInk
                )
            }
        }
    }
}
