package com.remoters.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Home
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.session.ManagedSession
import com.remoters.android.session.SessionConnectionState

@Composable
internal fun HomeTabPill(
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalRemotersColors.current
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = if (active) colors.canvas else Color.Transparent,
        border = if (active) BorderStroke(1.dp, colors.border) else null,
        shadowElevation = 0.dp,
        modifier = modifier
            .height(40.dp)
            .clip(RoundedCornerShape(6.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            Icon(
                imageVector = Icons.Rounded.Home,
                contentDescription = stringResource(R.string.cd_home),
                tint = if (active) colors.ink else colors.muted,
                modifier = Modifier.size(14.dp)
            )
            Text(
                text = stringResource(R.string.tab_home),
                fontSize = 12.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                color = if (active) colors.ink else colors.muted,
                maxLines = 1
            )
        }
    }
}

@Composable
internal fun SessionTabPill(
    session: ManagedSession,
    selected: Boolean,
    onClick: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    darkGlass: Boolean = false
) {
    val colors = LocalRemotersColors.current
    val snapshot by session.state.collectAsState()
    val dotColor = when (snapshot.connectionState) {
        SessionConnectionState.CONNECTED -> if (darkGlass) RemotersColors.Online else colors.online
        SessionConnectionState.CONNECTING,
        SessionConnectionState.RECONNECTING -> RemotersColors.Connecting
        SessionConnectionState.CLOSED -> if (darkGlass) RemotersColors.Danger else colors.danger
    }

    val containerColor = when {
        darkGlass && selected -> RemotersColors.Accent
        darkGlass -> RemotersColors.SessionGlassSurface
        selected -> colors.canvas
        else -> colors.surface
    }
    val borderColor = when {
        darkGlass && selected -> RemotersColors.Accent
        darkGlass -> RemotersColors.SessionGlassBorder
        else -> colors.border
    }
    val textColor = when {
        darkGlass && selected -> Color.White
        darkGlass -> RemotersColors.SessionGlassInk
        selected -> colors.ink
        else -> colors.muted
    }
    val closeTint = when {
        darkGlass && selected -> Color.White.copy(alpha = 0.85f)
        darkGlass -> RemotersColors.SessionGlassMuted
        else -> colors.subtle
    }

    Surface(
        shape = RoundedCornerShape(8.dp),
        color = containerColor,
        border = BorderStroke(1.dp, borderColor),
        shadowElevation = 0.dp,
        modifier = modifier
            .height(38.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(start = 10.dp, end = 2.dp),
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
                text = session.title,
                fontSize = 12.sp,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = textColor,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.widthIn(min = 36.dp, max = 124.dp)
            )
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .clickable(onClick = onClose),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = stringResource(R.string.cd_close_session),
                    tint = closeTint,
                    modifier = Modifier.size(14.dp)
                )
            }
        }
    }
}

@Composable
internal fun TopBarAddTabButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalRemotersColors.current
    Box(
        contentAlignment = Alignment.Center,
        modifier = modifier
            .size(40.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
    ) {
        Surface(
            shape = RoundedCornerShape(6.dp),
            color = colors.canvas,
            border = BorderStroke(1.dp, colors.border),
            shadowElevation = 0.dp,
            modifier = Modifier.size(30.dp)
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = Icons.Rounded.Add,
                    contentDescription = stringResource(R.string.action_connect),
                    tint = colors.muted,
                    modifier = Modifier.size(16.dp)
                )
            }
        }
    }
}

@Composable
internal fun AddHomeTabButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    darkGlass: Boolean = false
) {
    val colors = LocalRemotersColors.current
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (darkGlass) RemotersColors.SessionGlassSurface else colors.canvas,
        border = BorderStroke(
            width = 1.dp,
            color = if (darkGlass) RemotersColors.SessionGlassBorder else colors.border
        ),
        shadowElevation = 0.dp,
        modifier = modifier
            .height(38.dp)
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Icon(
                imageVector = Icons.Rounded.Add,
                contentDescription = stringResource(R.string.cd_home),
                tint = if (darkGlass) RemotersColors.SessionGlassInk else colors.ink,
                modifier = Modifier.size(14.dp)
            )
            Text(
                text = stringResource(R.string.tab_home),
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
                color = if (darkGlass) RemotersColors.SessionGlassInk else colors.ink,
                maxLines = 1
            )
        }
    }
}
