package com.remoters.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.nativebridge.NativeBridge
import com.remoters.android.video.VideoDecoder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.util.Locale
import kotlin.math.roundToInt

private enum class DeviceSheetTab {
    Control,
    Shares,
    GuestLinks,
    Edit
}

@Composable
internal fun MyDevicesTab(
    signedIn: Boolean,
    accountServerUrl: String,
    authToken: String,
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
    onDeviceUpdated: (AccountDevice) -> Unit,
    onDeleteDevice: (AccountDevice) -> Unit,
    onSelectNearbyHost: (NearbyHost) -> Unit,
    nearbyLoading: Boolean = false,
    onScanNearby: () -> Unit = onRefresh
) {
    val colors = LocalRemotersColors.current
    var expandedDeviceId by rememberSaveable { mutableStateOf<String?>(null) }
    var managingDeviceId by rememberSaveable { mutableStateOf<String?>(null) }
    var pendingDeleteDevice by remember { mutableStateOf<AccountDevice?>(null) }

    val ungroupedLabel = stringResource(R.string.group_ungrouped)
    val sections = remember(devices, ungroupedLabel) {
        groupAccountDevices(devices, ungroupedLabel)
    }
    val managingDevice = remember(devices, managingDeviceId) {
        devices.firstOrNull { it.deviceId == managingDeviceId }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .displayCutoutPadding()
            .imePadding()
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
                Row(
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    CompactPrimaryButton(
                        label = stringResource(R.string.action_open_account),
                        onClick = onGoAccount,
                        height = 42.dp,
                        shape = RoundedCornerShape(8.dp)
                    )
                    CompactSecondaryButton(
                        label = if (nearbyLoading) {
                            stringResource(R.string.status_scanning)
                        } else {
                            stringResource(R.string.action_scan_lan)
                        },
                        enabled = !nearbyLoading,
                        icon = Icons.Rounded.Refresh,
                        onClick = onScanNearby
                    )
                }
            }
            HorizontalDivider(thickness = 1.dp, color = colors.border)
        } else {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 6.dp),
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
                        .heightIn(min = 40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(enabled = !loading, onClick = onRefresh)
                        .padding(horizontal = 10.dp, vertical = 8.dp),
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
                sections.forEach { section ->
                    if (section.groupName.isNotEmpty()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(colors.sidebar)
                                .padding(horizontal = 20.dp, vertical = 7.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = section.groupName,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = colors.muted
                            )
                            Text(
                                text = "${section.devices.size}",
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                                color = colors.subtle
                            )
                        }
                        HorizontalDivider(thickness = 1.dp, color = colors.border)
                    }

                    section.devices.forEach { device ->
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
                            onManage = { managingDeviceId = device.deviceId },
                            onDelete = { pendingDeleteDevice = device }
                        )
                        HorizontalDivider(thickness = 1.dp, color = colors.border)
                    }
                }
            }
        }

        // Nearby section: shown when hosts are discovered, or with an explicit empty-state hint when signed out
        if (nearbyHosts.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = stringResource(R.string.nearby_header),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = colors.muted
                )
                Row(
                    modifier = Modifier
                        .heightIn(min = 40.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .clickable(enabled = !nearbyLoading, onClick = onScanNearby)
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = null,
                        tint = if (nearbyLoading) colors.subtle else colors.muted,
                        modifier = Modifier.size(14.dp)
                    )
                    Text(
                        text = if (nearbyLoading) {
                            stringResource(R.string.status_scanning)
                        } else {
                            stringResource(R.string.action_scan_lan)
                        },
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (nearbyLoading) colors.subtle else colors.muted
                    )
                }
            }
            HorizontalDivider(thickness = 1.dp, color = colors.border)

            nearbyHosts.forEach { host ->
                NearbyFlatRow(
                    host = host,
                    onUse = { onSelectNearbyHost(host) }
                )
                HorizontalDivider(thickness = 1.dp, color = colors.border)
            }
        } else if (!signedIn) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 16.dp)
            ) {
                Text(
                    text = stringResource(R.string.nearby_empty),
                    fontSize = 12.sp,
                    color = colors.muted
                )
            }
        }
    }

    if (signedIn && managingDevice != null) {
        DeviceControlSheet(
            serverUrl = accountServerUrl,
            token = authToken,
            device = managingDevice,
            onDeviceUpdated = onDeviceUpdated,
            onRefreshDevices = onRefresh,
            onDismiss = { managingDeviceId = null }
        )
    }

    pendingDeleteDevice?.let { target ->
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_remove_device_title),
            message = stringResource(R.string.confirm_remove_device_message, target.name),
            confirmLabel = stringResource(R.string.action_remove),
            onConfirm = {
                pendingDeleteDevice = null
                onDeleteDevice(target)
            },
            onDismiss = { pendingDeleteDevice = null }
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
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
    onManage: () -> Unit,
    onDelete: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val canConnect = device.canConnect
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
        device.hostAddress.isNullOrBlank() && !device.relayAvailable ->
            stringResource(R.string.device_no_address_hint)
        else -> null
    }

    val telemetryChips = buildTelemetryChips(device)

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
                verticalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    Text(
                        text = device.name,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (device.online) colors.ink else colors.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false)
                    )
                    if (device.isShared) {
                        val permLabel = if (device.effectivePermission == "view_only") {
                            stringResource(R.string.device_view_only_badge)
                        } else {
                            stringResource(R.string.badge_control)
                        }
                        AccountStatusPill(label = permLabel, accent = colors.ink)
                    }
                }

                if (device.isShared && !device.ownerUsername.isNullOrBlank()) {
                    Text(
                        text = stringResource(R.string.device_shared_by, device.ownerUsername),
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        color = colors.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }

                Text(
                    text = subtitle,
                    fontSize = 12.sp,
                    color = colors.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )

                if (telemetryChips.isNotEmpty() || device.tags.isNotEmpty()) {
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp)
                    ) {
                        telemetryChips.forEach { (label, highlight) ->
                            DeviceMetaChip(label = label, highlight = highlight)
                        }
                        device.tags.forEach { tag ->
                            DeviceMetaChip(label = "#$tag", highlight = false)
                        }
                    }
                }
            }

            if (canConnect) {
                CompactPrimaryButton(
                    label = if (device.viewOnly) {
                        stringResource(R.string.action_view)
                    } else {
                        stringResource(R.string.action_connect)
                    },
                    onClick = onConnect,
                    height = 40.dp,
                    shape = CircleShape,
                    horizontalPadding = 16.dp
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
                verticalArrangement = Arrangement.spacedBy(8.dp)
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

                if (device.isOwner) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_manage_device),
                            onClick = onManage
                        )

                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier
                                .heightIn(min = 40.dp)
                                .clip(RoundedCornerShape(6.dp))
                                .clickable(onClick = onDelete)
                                .padding(horizontal = 10.dp, vertical = 8.dp)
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
    }
}

@Composable
private fun buildTelemetryChips(device: AccountDevice): List<Pair<String, Boolean>> {
    val chips = mutableListOf<Pair<String, Boolean>>()
    if (device.controlConnected) {
        chips.add(stringResource(R.string.badge_live) to true)
    }
    if (device.hasIroh) {
        chips.add(
            if (!device.irohRelayUrl.isNullOrBlank()) {
                stringResource(R.string.badge_iroh_relay)
            } else {
                stringResource(R.string.badge_iroh_p2p)
            } to true
        )
    } else if (device.relayAvailable) {
        chips.add(stringResource(R.string.badge_relay) to true)
    }
    if (device.requireApproval) {
        chips.add(stringResource(R.string.badge_approval) to false)
    }
    val m = device.metrics
    if (m != null) {
        m.cpuPercent?.let { cpu ->
            chips.add("CPU ${cpu.roundToInt()}%" to false)
        }
        m.memoryMb?.let { mb ->
            val ramLabel = if (mb >= 1024L) {
                String.format(Locale.US, "%.1f GB", mb / 1024.0)
            } else {
                "$mb MB"
            }
            chips.add("RAM $ramLabel" to false)
        }
        m.encoder?.takeIf { it.isNotBlank() }?.let { enc ->
            chips.add(enc to false)
        }
        if (m.viewerCount > 0) {
            chips.add(stringResource(R.string.chip_viewers, m.viewerCount) to true)
        }
    }
    return chips
}

@Composable
private fun DeviceMetaChip(label: String, highlight: Boolean) {
    val colors = LocalRemotersColors.current
    val borderColor = if (highlight) colors.online.copy(alpha = 0.4f) else colors.border
    val textColor = if (highlight) colors.online else colors.muted
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(4.dp))
            .background(colors.surface)
            .border(1.dp, borderColor, RoundedCornerShape(4.dp))
            .padding(horizontal = 5.dp, vertical = 1.dp)
    ) {
        Text(
            text = label,
            fontSize = 10.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Medium,
            color = textColor,
            maxLines = 1
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
private fun DeviceControlSheet(
    serverUrl: String,
    token: String,
    device: AccountDevice,
    onDeviceUpdated: (AccountDevice) -> Unit,
    onRefreshDevices: () -> Unit,
    onDismiss: () -> Unit
) {
    val colors = LocalRemotersColors.current
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val scope = rememberCoroutineScope()
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    var selectedTab by remember { mutableStateOf(DeviceSheetTab.Control) }
    var busy by remember { mutableStateOf(false) }
    var notice by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    // Shares state
    var shares by remember { mutableStateOf<List<DeviceShareRecord>>(emptyList()) }
    var shareUsername by remember { mutableStateOf("") }
    var sharePermission by remember { mutableStateOf("view_only") }
    var shareAllowFiles by remember { mutableStateOf(false) }
    var shareRequireApproval by remember { mutableStateOf(false) }

    // Guest links state
    var guestInvites by remember { mutableStateOf<List<GuestInviteRecord>>(emptyList()) }
    var guestLabel by remember { mutableStateOf("") }
    var guestPermission by remember { mutableStateOf("view_only") }
    var guestMaxUses by remember { mutableStateOf("1") }
    var guestExpiresHours by remember { mutableStateOf("1") }
    var copiedGuestId by remember { mutableStateOf<String?>(null) }

    // Pending destructive confirmations
    var pendingRevokeShare by remember { mutableStateOf<DeviceShareRecord?>(null) }
    var pendingRevokeGuest by remember { mutableStateOf<GuestInviteRecord?>(null) }

    LaunchedEffect(copiedGuestId) {
        if (copiedGuestId != null) {
            delay(1500L)
            copiedGuestId = null
        }
    }

    // Edit device state
    var editName by remember(device.deviceId, device.name) { mutableStateOf(device.name) }
    var editGroup by remember(device.deviceId, device.groupName) {
        mutableStateOf(device.groupName.orEmpty())
    }
    var editTags by remember(device.deviceId, device.tags) {
        mutableStateOf(device.tags.joinToString(", "))
    }
    var editMac by remember(device.deviceId, device.macAddress) {
        mutableStateOf(device.macAddress.orEmpty())
    }
    var editRequireApproval by remember(device.deviceId, device.requireApproval) {
        mutableStateOf(device.requireApproval)
    }

    fun loadShares() {
        scope.launch {
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListDeviceShares(serverUrl, token, device.deviceId)
                }.fold(
                    onSuccess = { JsonParsers.parseDeviceShares(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { shares = it }
                .onFailure { notice = (it.message ?: context.getString(R.string.err_load_shares)) to true }
        }
    }

    fun loadGuestInvites() {
        scope.launch {
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountListGuestInvites(serverUrl, token, device.deviceId)
                }.fold(
                    onSuccess = { JsonParsers.parseGuestInvites(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { guestInvites = it }
                .onFailure { notice = (it.message ?: context.getString(R.string.err_load_guest_links)) to true }
        }
    }

    fun sendCommand(commandType: String, payload: String? = null) {
        scope.launch {
            busy = true
            notice = null
            val res = withContext(Dispatchers.IO) {
                runCatching {
                    NativeBridge.accountSendDeviceCommand(
                        serverUrl,
                        token,
                        device.deviceId,
                        commandType,
                        payload
                    )
                }.fold(
                    onSuccess = { JsonParsers.parseDeviceCommandResult(it) },
                    onFailure = { Result.failure(it) }
                )
            }
            res.onSuccess { cmd ->
                cmd.snapshot?.let { snap ->
                    onDeviceUpdated(
                        device.copy(
                            sharing = snap.sharing,
                            viewOnly = snap.viewOnly,
                            hostAddress = snap.hostAddress ?: device.hostAddress,
                            pairingCode = snap.pairingCode ?: device.pairingCode,
                            displayLabel = snap.displayLabel.ifBlank { device.displayLabel },
                            metrics = snap.metrics ?: device.metrics
                        )
                    )
                }
                notice = (cmd.message ?: context.getString(R.string.command_sent_notice)) to false
                onRefreshDevices()
            }.onFailure {
                notice = (it.message ?: context.getString(R.string.err_command_failed)) to true
            }
            busy = false
        }
    }

    LaunchedEffect(selectedTab, device.deviceId) {
        when (selectedTab) {
            DeviceSheetTab.Shares -> loadShares()
            DeviceSheetTab.GuestLinks -> loadGuestInvites()
            else -> Unit
        }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = colors.canvas,
        contentColor = colors.ink
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .displayCutoutPadding()
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp)
                .padding(bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp)
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = device.name,
                    fontSize = 18.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.ink
                )
                Text(
                    text = listOfNotNull(
                        device.platform.takeIf { it.isNotBlank() },
                        device.hostAddress
                    ).joinToString(" · "),
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    color = colors.muted
                )
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                CompactChip(
                    label = stringResource(R.string.sheet_control_tower_title),
                    selected = selectedTab == DeviceSheetTab.Control,
                    onClick = { selectedTab = DeviceSheetTab.Control; notice = null }
                )
                CompactChip(
                    label = stringResource(R.string.section_device_shares),
                    selected = selectedTab == DeviceSheetTab.Shares,
                    onClick = { selectedTab = DeviceSheetTab.Shares; notice = null }
                )
                CompactChip(
                    label = stringResource(R.string.section_guest_links),
                    selected = selectedTab == DeviceSheetTab.GuestLinks,
                    onClick = { selectedTab = DeviceSheetTab.GuestLinks; notice = null }
                )
                CompactChip(
                    label = stringResource(R.string.section_edit_device),
                    selected = selectedTab == DeviceSheetTab.Edit,
                    onClick = { selectedTab = DeviceSheetTab.Edit; notice = null }
                )
            }

            notice?.let { (msg, isErr) -> NoticeBanner(message = msg, isError = isErr) }

            when (selectedTab) {
                DeviceSheetTab.Control -> {
                    if (!device.controlConnected) {
                        NoticeBanner(
                            message = stringResource(R.string.device_control_offline_hint),
                            isError = false
                        )
                    }

                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        CompactPrimaryButton(
                            label = if (device.sharing) {
                                stringResource(R.string.action_stop_share)
                            } else {
                                stringResource(R.string.action_start_share)
                            },
                            enabled = !busy && device.controlConnected,
                            height = 40.dp,
                            onClick = {
                                if (device.sharing) {
                                    sendCommand("stop_share")
                                } else {
                                    sendCommand("start_share")
                                }
                            }
                        )
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_rotate_code),
                            enabled = !busy && device.controlConnected,
                            onClick = { sendCommand("rotate_code") }
                        )
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_privacy_on),
                            enabled = !busy && device.controlConnected,
                            onClick = {
                                sendCommand(
                                    "set_privacy_screen",
                                    JSONObject().put("enabled", true).toString()
                                )
                            }
                        )
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_privacy_off),
                            enabled = !busy && device.controlConnected,
                            onClick = {
                                sendCommand(
                                    "set_privacy_screen",
                                    JSONObject().put("enabled", false).toString()
                                )
                            }
                        )
                        CompactSecondaryButton(
                            label = if (device.viewOnly) {
                                stringResource(R.string.action_mode_control)
                            } else {
                                stringResource(R.string.action_mode_view_only)
                            },
                            enabled = !busy && device.controlConnected,
                            onClick = {
                                sendCommand(
                                    "set_control_mode",
                                    JSONObject().put("view_only", !device.viewOnly).toString()
                                )
                            }
                        )
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_disconnect_peer),
                            enabled = !busy && device.controlConnected,
                            onClick = { sendCommand("disconnect_peer") }
                        )
                        CompactSecondaryButton(
                            label = stringResource(R.string.action_wake_lan),
                            enabled = !busy,
                            onClick = {
                                scope.launch {
                                    busy = true
                                    notice = null
                                    val res = withContext(Dispatchers.IO) {
                                        runCatching {
                                            NativeBridge.accountSendDeviceWol(
                                                serverUrl,
                                                token,
                                                device.deviceId,
                                                device.macAddress,
                                                null,
                                                null
                                            )
                                        }.fold(
                                            onSuccess = { JsonParsers.parseWolResult(it) },
                                            onFailure = { Result.failure(it) }
                                        )
                                    }
                                    res.onSuccess { wol ->
                                        notice = context.getString(
                                            R.string.wol_sent_notice,
                                            wol.macAddress.ifBlank { wol.via }
                                        ) to false
                                    }.onFailure {
                                        notice = (it.message ?: context.getString(R.string.err_wol_failed)) to true
                                    }
                                    busy = false
                                }
                            }
                        )
                    }
                }

                DeviceSheetTab.Shares -> {
                    RemotersField(
                        value = shareUsername,
                        onValueChange = { shareUsername = it },
                        label = stringResource(R.string.field_username),
                        placeholder = stringResource(R.string.field_username_placeholder),
                        keyboardType = KeyboardType.Ascii,
                        imeAction = ImeAction.Done
                    )
                    ChipSelectorRow(
                        label = stringResource(R.string.field_permission),
                        options = listOf(
                            "view_only" to stringResource(R.string.perm_view_only),
                            "control" to stringResource(R.string.perm_control)
                        ),
                        selected = sharePermission,
                        onSelect = { sharePermission = it }
                    )
                    ToggleOptionRow(
                        label = stringResource(R.string.toggle_allow_file_transfer),
                        checked = shareAllowFiles,
                        onCheckedChange = { shareAllowFiles = it }
                    )
                    ToggleOptionRow(
                        label = stringResource(R.string.toggle_require_approval),
                        checked = shareRequireApproval,
                        onCheckedChange = { shareRequireApproval = it }
                    )
                    CompactPrimaryButton(
                        label = if (busy) {
                            stringResource(R.string.status_working)
                        } else {
                            stringResource(R.string.action_share_device)
                        },
                        enabled = !busy && shareUsername.isNotBlank(),
                        height = 42.dp,
                        onClick = {
                            scope.launch {
                                busy = true
                                notice = null
                                val target = shareUsername.trim()
                                val res = withContext(Dispatchers.IO) {
                                    runCatching {
                                        NativeBridge.accountCreateDeviceShare(
                                            serverUrl,
                                            token,
                                            device.deviceId,
                                            target,
                                            sharePermission,
                                            shareAllowFiles,
                                            shareRequireApproval,
                                            0L
                                        )
                                    }.fold(
                                        onSuccess = { JsonParsers.parseDeviceShare(it) },
                                        onFailure = { Result.failure(it) }
                                    )
                                }
                                res.onSuccess { created ->
                                    shareUsername = ""
                                    shares = shares.filterNot { it.granteeUserId == created.granteeUserId } + created
                                    notice = context.getString(
                                        R.string.share_created_notice,
                                        created.granteeUsername
                                    ) to false
                                }.onFailure {
                                    notice = (it.message ?: context.getString(R.string.err_share_device)) to true
                                }
                                busy = false
                            }
                        }
                    )

                    HorizontalDivider(thickness = 1.dp, color = colors.border)

                    if (shares.isEmpty()) {
                        Text(
                            text = stringResource(R.string.shares_empty),
                            fontSize = 12.sp,
                            color = colors.muted
                        )
                    } else {
                        shares.forEach { share ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 4.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = "@${share.granteeUsername}",
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = colors.ink
                                    )
                                    Text(
                                        text = if (share.permission == "control") {
                                            stringResource(R.string.perm_control)
                                        } else {
                                            stringResource(R.string.perm_view_only)
                                        },
                                        fontSize = 11.sp,
                                        color = colors.muted
                                    )
                                }
                                Box(
                                    contentAlignment = Alignment.Center,
                                    modifier = Modifier
                                        .heightIn(min = 40.dp)
                                        .clip(RoundedCornerShape(6.dp))
                                        .clickable { pendingRevokeShare = share }
                                        .padding(horizontal = 10.dp, vertical = 8.dp)
                                ) {
                                    Text(
                                        text = stringResource(R.string.action_revoke),
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = colors.danger
                                    )
                                }
                            }
                        }
                    }
                }

                DeviceSheetTab.GuestLinks -> {
                    RemotersField(
                        value = guestLabel,
                        onValueChange = { guestLabel = it },
                        label = stringResource(R.string.field_guest_label),
                        placeholder = stringResource(R.string.field_guest_label_placeholder),
                        ascii = false,
                        keyboardType = KeyboardType.Text,
                        imeAction = ImeAction.Next
                    )
                    ChipSelectorRow(
                        label = stringResource(R.string.field_permission),
                        options = listOf(
                            "view_only" to stringResource(R.string.perm_view_only),
                            "control" to stringResource(R.string.perm_control)
                        ),
                        selected = guestPermission,
                        onSelect = { guestPermission = it }
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Box(modifier = Modifier.weight(1f)) {
                            RemotersField(
                                value = guestMaxUses,
                                onValueChange = { guestMaxUses = it.filter(Char::isDigit).take(4) },
                                label = stringResource(R.string.field_max_uses),
                                placeholder = "1",
                                monospace = true,
                                keyboardType = KeyboardType.Number,
                                imeAction = ImeAction.Next
                            )
                        }
                        Box(modifier = Modifier.weight(1f)) {
                            RemotersField(
                                value = guestExpiresHours,
                                onValueChange = { guestExpiresHours = it.filter(Char::isDigit).take(4) },
                                label = stringResource(R.string.field_expires_hours),
                                placeholder = "1",
                                monospace = true,
                                keyboardType = KeyboardType.Number,
                                imeAction = ImeAction.Done
                            )
                        }
                    }
                    CompactPrimaryButton(
                        label = if (busy) {
                            stringResource(R.string.status_working)
                        } else {
                            stringResource(R.string.action_create_guest_link)
                        },
                        enabled = !busy,
                        height = 42.dp,
                        onClick = {
                            scope.launch {
                                busy = true
                                notice = null
                                val maxUses = guestMaxUses.toIntOrNull()?.coerceAtLeast(0) ?: 1
                                val expiresSecs =
                                    (guestExpiresHours.toLongOrNull()?.coerceAtLeast(1L) ?: 1L) * 3600L
                                val res = withContext(Dispatchers.IO) {
                                    runCatching {
                                        NativeBridge.accountCreateGuestInvite(
                                            serverUrl,
                                            token,
                                            device.deviceId,
                                            guestLabel.trim().ifBlank { null },
                                            guestPermission,
                                            maxUses,
                                            expiresSecs
                                        )
                                    }.fold(
                                        onSuccess = { JsonParsers.parseGuestInvite(it) },
                                        onFailure = { Result.failure(it) }
                                    )
                                }
                                res.onSuccess { created ->
                                    guestLabel = ""
                                    guestInvites = listOf(created) + guestInvites
                                }.onFailure {
                                    notice = (it.message ?: context.getString(R.string.err_create_guest_link)) to true
                                }
                                busy = false
                            }
                        }
                    )

                    HorizontalDivider(thickness = 1.dp, color = colors.border)

                    if (guestInvites.isEmpty()) {
                        Text(
                            text = stringResource(R.string.guest_links_empty),
                            fontSize = 12.sp,
                            color = colors.muted
                        )
                    } else {
                        guestInvites.forEach { invite ->
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 4.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = invite.label ?: invite.code,
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = if (invite.isRevoked) colors.subtle else colors.ink,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis
                                    )
                                    val uses = if (invite.maxUses == 0) {
                                        stringResource(R.string.invite_unlimited_uses, invite.usesCount)
                                    } else {
                                        stringResource(
                                            R.string.invite_uses_format,
                                            invite.usesCount,
                                            invite.maxUses
                                        )
                                    }
                                    val permLabel = if (invite.permission == "control") {
                                        stringResource(R.string.perm_control)
                                    } else {
                                        stringResource(R.string.perm_view_only)
                                    }
                                    Text(
                                        text = "$permLabel · $uses",
                                        fontSize = 11.sp,
                                        color = colors.muted
                                    )
                                }

                                Row(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    if (invite.isRevoked) {
                                        AccountStatusPill(
                                            label = stringResource(R.string.badge_revoked),
                                            accent = colors.subtle
                                        )
                                    } else {
                                        CompactSecondaryButton(
                                            label = if (copiedGuestId == invite.id) {
                                                stringResource(R.string.status_copied)
                                            } else {
                                                stringResource(R.string.action_copy_link)
                                            },
                                            onClick = {
                                                val url = buildGuestShareUrl(serverUrl, invite.code)
                                                clipboard.setText(AnnotatedString(url))
                                                copiedGuestId = invite.id
                                            }
                                        )
                                        Box(
                                            contentAlignment = Alignment.Center,
                                            modifier = Modifier
                                                .heightIn(min = 40.dp)
                                                .clip(RoundedCornerShape(6.dp))
                                                .clickable { pendingRevokeGuest = invite }
                                                .padding(horizontal = 10.dp, vertical = 8.dp)
                                        ) {
                                            Text(
                                                text = stringResource(R.string.action_revoke),
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.Medium,
                                                color = colors.danger
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                DeviceSheetTab.Edit -> {
                    RemotersField(
                        value = editName,
                        onValueChange = { editName = it },
                        label = stringResource(R.string.field_device_name),
                        placeholder = device.name,
                        ascii = false,
                        keyboardType = KeyboardType.Text,
                        imeAction = ImeAction.Next
                    )
                    RemotersField(
                        value = editGroup,
                        onValueChange = { editGroup = it },
                        label = stringResource(R.string.field_group_name),
                        placeholder = stringResource(R.string.field_group_placeholder),
                        ascii = false,
                        keyboardType = KeyboardType.Text,
                        imeAction = ImeAction.Next
                    )
                    RemotersField(
                        value = editTags,
                        onValueChange = { editTags = it },
                        label = stringResource(R.string.field_tags),
                        placeholder = stringResource(R.string.field_tags_placeholder),
                        ascii = false,
                        keyboardType = KeyboardType.Text,
                        imeAction = ImeAction.Next
                    )
                    RemotersField(
                        value = editMac,
                        onValueChange = { editMac = it },
                        label = stringResource(R.string.field_mac_address),
                        placeholder = stringResource(R.string.field_mac_placeholder),
                        monospace = true,
                        keyboardType = KeyboardType.Ascii,
                        imeAction = ImeAction.Done
                    )
                    ToggleOptionRow(
                        label = stringResource(R.string.toggle_require_approval),
                        checked = editRequireApproval,
                        onCheckedChange = { editRequireApproval = it }
                    )
                    CompactPrimaryButton(
                        label = if (busy) {
                            stringResource(R.string.status_working)
                        } else {
                            stringResource(R.string.action_save)
                        },
                        enabled = !busy && editName.isNotBlank(),
                        height = 42.dp,
                        onClick = {
                            scope.launch {
                                busy = true
                                notice = null
                                val parsedTags = editTags
                                    .split(',')
                                    .map { it.trim() }
                                    .filter { it.isNotEmpty() }
                                val payload = JsonParsers.buildUpdateDeviceJson(
                                    name = editName,
                                    groupName = editGroup,
                                    tags = parsedTags,
                                    macAddress = editMac,
                                    requireApproval = editRequireApproval
                                )
                                val res = withContext(Dispatchers.IO) {
                                    runCatching {
                                        NativeBridge.accountUpdateDevice(
                                            serverUrl,
                                            token,
                                            device.deviceId,
                                            payload
                                        )
                                    }.fold(
                                        onSuccess = { JsonParsers.parseDevice(it) },
                                        onFailure = { Result.failure(it) }
                                    )
                                }
                                res.onSuccess { updated ->
                                    onDeviceUpdated(updated)
                                    notice = context.getString(R.string.device_saved_notice) to false
                                }.onFailure {
                                    notice = (it.message ?: context.getString(R.string.err_save_device)) to true
                                }
                                busy = false
                            }
                        }
                    )
                }
            }
        }
    }

    pendingRevokeShare?.let { share ->
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_revoke_share_title),
            message = stringResource(R.string.confirm_revoke_share_message, share.granteeUsername),
            confirmLabel = stringResource(R.string.action_revoke),
            onConfirm = {
                pendingRevokeShare = null
                scope.launch {
                    val res = withContext(Dispatchers.IO) {
                        runCatching {
                            NativeBridge.accountRevokeDeviceShare(
                                serverUrl,
                                token,
                                device.deviceId,
                                share.granteeUserId
                            )
                        }.fold(
                            onSuccess = { JsonParsers.parseOkResult(it) },
                            onFailure = { Result.failure(it) }
                        )
                    }
                    res.onSuccess {
                        shares = shares.filterNot { it.granteeUserId == share.granteeUserId }
                    }.onFailure {
                        notice = (it.message ?: context.getString(R.string.err_revoke_share)) to true
                    }
                }
            },
            onDismiss = { pendingRevokeShare = null }
        )
    }

    pendingRevokeGuest?.let { invite ->
        ConfirmActionDialog(
            title = stringResource(R.string.confirm_revoke_guest_title),
            message = stringResource(R.string.confirm_revoke_guest_message),
            confirmLabel = stringResource(R.string.action_revoke),
            onConfirm = {
                pendingRevokeGuest = null
                scope.launch {
                    val res = withContext(Dispatchers.IO) {
                        runCatching {
                            NativeBridge.accountRevokeGuestInvite(
                                serverUrl,
                                token,
                                device.deviceId,
                                invite.id
                            )
                        }.fold(
                            onSuccess = { JsonParsers.parseOkResult(it) },
                            onFailure = { Result.failure(it) }
                        )
                    }
                    res.onSuccess { loadGuestInvites() }
                        .onFailure {
                            notice = (it.message ?: context.getString(R.string.err_revoke_failed)) to true
                        }
                }
            },
            onDismiss = { pendingRevokeGuest = null }
        )
    }
}

@Composable
private fun ToggleOptionRow(
    label: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit
) {
    val colors = LocalRemotersColors.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = label,
            fontSize = 13.sp,
            fontWeight = FontWeight.Medium,
            color = colors.ink,
            modifier = Modifier.weight(1f)
        )
        Switch(
            checked = checked,
            onCheckedChange = onCheckedChange
        )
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
            height = 40.dp,
            shape = CircleShape,
            horizontalPadding = 16.dp
        )
    }
}
