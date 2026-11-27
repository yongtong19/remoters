package com.remoters.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.video.VideoDecoder

@Composable
internal fun MyDevicesTab(
    signedIn: Boolean,
    devices: List<AccountDevice>,
    loading: Boolean,
    error: String?,
    nearbyHosts: List<NearbyHost>,
    nativeDisplaySize: NativeDisplaySize,
    resolutionChoice: ResolutionChoice,
    onResolutionChange: (ResolutionChoice) -> Unit,
    codecPref: Int,
    onCodecChange: (Int) -> Unit,
    hdrEnabled: Boolean,
    onHdrChange: (Boolean) -> Unit,
    maxFps: Int,
    onFpsChange: (Int) -> Unit,
    bitrateMbps: Int,
    onBitrateChange: (Int) -> Unit,
    framePacingMode: VideoDecoder.FramePacingMode,
    onFramePacingChange: (VideoDecoder.FramePacingMode) -> Unit,
    onRefresh: () -> Unit,
    onGoAccount: () -> Unit,
    onConnectDevice: (AccountDevice) -> Unit,
    onDeleteDevice: (AccountDevice) -> Unit,
    onSelectNearbyHost: (NearbyHost) -> Unit
) {
    val colors = LocalRemotersColors.current
    var expandedDeviceId by rememberSaveable { mutableStateOf<String?>(null) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .verticalScroll(rememberScrollState())
    ) {
        if (!signedIn) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 24.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Text(
                    text = stringResource(R.string.devices_sign_in_title),
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.ink
                )
                Text(
                    text = stringResource(R.string.devices_sign_in_desc),
                    fontSize = 13.sp,
                    color = colors.muted
                )
                CompactPrimaryButton(
                    label = stringResource(R.string.action_open_account),
                    onClick = onGoAccount,
                    height = 40.dp,
                    shape = RoundedCornerShape(8.dp)
                )
            }
            HorizontalDivider(thickness = 1.dp, color = colors.border)
        } else {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 12.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = stringResource(R.string.devices_registered_count, devices.size),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = colors.muted
                )
                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(enabled = !loading, onClick = onRefresh)
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = null,
                        tint = if (loading) colors.subtle else colors.muted,
                        modifier = Modifier.size(14.dp)
                    )
                    Text(
                        text = if (loading) {
                            stringResource(R.string.status_refreshing)
                        } else {
                            stringResource(R.string.action_refresh)
                        },
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (loading) colors.subtle else colors.muted
                    )
                }
            }
            HorizontalDivider(thickness = 1.dp, color = colors.border)

            if (error != null) {
                Box(modifier = Modifier.padding(horizontal = 20.dp, vertical = 12.dp)) {
                    NoticeBanner(message = error, isError = true)
                }
            }

            if (loading && devices.isEmpty()) {
                Box(
                    Modifier
                        .fillMaxWidth()
                        .padding(32.dp),
                    contentAlignment = Alignment.Center
                ) {
                    CircularProgressIndicator(
                        color = colors.ink,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(22.dp)
                    )
                }
            } else if (devices.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp, vertical = 20.dp)
                ) {
                    Text(
                        text = stringResource(R.string.devices_empty),
                        fontSize = 13.sp,
                        color = colors.muted
                    )
                }
                HorizontalDivider(thickness = 1.dp, color = colors.border)
            } else {
                devices.forEach { device ->
                    DeviceFlatRow(
                        device = device,
                        expanded = expandedDeviceId == device.deviceId,
                        nativeDisplaySize = nativeDisplaySize,
                        resolutionChoice = resolutionChoice,
                        onResolutionChange = onResolutionChange,
                        codecPref = codecPref,
                        onCodecChange = onCodecChange,
                        hdrEnabled = hdrEnabled,
                        onHdrChange = onHdrChange,
                        maxFps = maxFps,
                        onFpsChange = onFpsChange,
                        bitrateMbps = bitrateMbps,
                        onBitrateChange = onBitrateChange,
                        framePacingMode = framePacingMode,
                        onFramePacingChange = onFramePacingChange,
                        onToggleExpand = {
                            expandedDeviceId = if (expandedDeviceId == device.deviceId) {
                                null
                            } else {
                                device.deviceId
                            }
                        },
                        onConnect = { onConnectDevice(device) },
                        onDelete = { onDeleteDevice(device) }
                    )
                    HorizontalDivider(thickness = 1.dp, color = colors.border)
                }
            }
        }

        // Nearby section: hidden completely when empty (only shown when hosts are discovered)
        if (nearbyHosts.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 12.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = stringResource(R.string.nearby_header),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = colors.muted
                )
            }
            HorizontalDivider(thickness = 1.dp, color = colors.border)

            nearbyHosts.forEach { host ->
                NearbyFlatRow(
                    host = host,
                    onUse = { onSelectNearbyHost(host) }
                )
                HorizontalDivider(thickness = 1.dp, color = colors.border)
            }
        }
    }
}

@Composable
private fun DeviceFlatRow(
    device: AccountDevice,
    expanded: Boolean,
    nativeDisplaySize: NativeDisplaySize,
    resolutionChoice: ResolutionChoice,
    onResolutionChange: (ResolutionChoice) -> Unit,
    codecPref: Int,
    onCodecChange: (Int) -> Unit,
    hdrEnabled: Boolean,
    onHdrChange: (Boolean) -> Unit,
    maxFps: Int,
    onFpsChange: (Int) -> Unit,
    bitrateMbps: Int,
    onBitrateChange: (Int) -> Unit,
    framePacingMode: VideoDecoder.FramePacingMode,
    onFramePacingChange: (VideoDecoder.FramePacingMode) -> Unit,
    onToggleExpand: () -> Unit,
    onConnect: () -> Unit,
    onDelete: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val canConnect = device.online && device.sharing && !device.hostAddress.isNullOrBlank()
    val statusText = when {
        device.online && device.sharing -> stringResource(R.string.status_sharing)
        device.online -> stringResource(R.string.status_online)
        else -> stringResource(R.string.status_offline)
    }
    val subtitle = listOfNotNull(
        device.platform.takeIf { it.isNotBlank() },
        device.hostAddress?.takeIf { it.isNotBlank() } ?: statusText
    ).joinToString(" · ")

    val disabledReason = when {
        !device.online -> stringResource(R.string.device_offline_hint)
        !device.sharing -> stringResource(R.string.device_not_sharing_hint)
        device.hostAddress.isNullOrBlank() -> stringResource(R.string.device_no_address_hint)
        else -> null
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(if (expanded) colors.surface.copy(alpha = 0.45f) else colors.canvas)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onToggleExpand)
                .padding(horizontal = 20.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            StatusDot(
                online = device.online,
                sharing = device.sharing,
                size = 6.dp
            )

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(2.dp)
            ) {
                Text(
                    text = device.name,
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = if (device.online) colors.ink else colors.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Text(
                    text = subtitle,
                    fontSize = 12.sp,
                    color = colors.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }

            if (canConnect) {
                CompactPrimaryButton(
                    label = if (device.viewOnly) {
                        stringResource(R.string.action_view)
                    } else {
                        stringResource(R.string.action_connect)
                    },
                    onClick = onConnect,
                    height = 32.dp,
                    shape = CircleShape,
                    horizontalPadding = 14.dp
                )
            } else {
                Text(
                    text = statusText,
                    fontSize = 12.sp,
                    color = colors.subtle,
                    maxLines = 1
                )
            }
        }

        AnimatedVisibility(
            visible = expanded,
            enter = fadeIn() + expandVertically(),
            exit = fadeOut() + shrinkVertically()
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 38.dp, end = 20.dp, bottom = 14.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                if (device.displayLabel.isNotBlank()) {
                    Text(
                        text = device.displayLabel,
                        fontSize = 12.sp,
                        color = colors.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }

                if (canConnect) {
                    AdvancedOptionsCard(
                        nativeDisplaySize = nativeDisplaySize,
                        resolutionChoice = resolutionChoice,
                        onResolutionChange = onResolutionChange,
                        codecPref = codecPref,
                        onCodecChange = onCodecChange,
                        hdrEnabled = hdrEnabled,
                        onHdrChange = onHdrChange,
                        maxFps = maxFps,
                        onFpsChange = onFpsChange,
                        bitrateMbps = bitrateMbps,
                        onBitrateChange = onBitrateChange,
                        framePacingMode = framePacingMode,
                        onFramePacingChange = onFramePacingChange
                    )
                } else if (disabledReason != null) {
                    Text(
                        text = disabledReason,
                        fontSize = 12.sp,
                        color = colors.muted
                    )
                }

                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(onClick = onDelete)
                        .padding(vertical = 4.dp)
                ) {
                    Text(
                        text = stringResource(R.string.action_remove),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = colors.danger
                    )
                }
            }
        }
    }
}

@Composable
private fun NearbyFlatRow(
    host: NearbyHost,
    onUse: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val subtitle = listOfNotNull(
        host.platform.takeIf { it.isNotBlank() },
        host.address.takeIf { it.isNotBlank() }
    ).joinToString(" · ")

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(colors.canvas)
            .clickable(onClick = onUse)
            .padding(horizontal = 20.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        StatusDot(online = true, sharing = true, size = 6.dp)

        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp)
        ) {
            Text(
                text = host.hostName,
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                color = colors.ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
            Text(
                text = subtitle,
                fontSize = 12.sp,
                color = colors.muted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }

        CompactPrimaryButton(
            label = stringResource(R.string.action_use),
            onClick = onUse,
            height = 32.dp,
            shape = CircleShape,
            horizontalPadding = 14.dp
        )
    }
}
