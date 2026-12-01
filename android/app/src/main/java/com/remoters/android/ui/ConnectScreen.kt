package com.remoters.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.remoters.android.R
import com.remoters.android.video.VideoDecoder

@Composable
internal fun ConnectTab(
    address: String,
    onAddressChange: (String) -> Unit,
    pairingCode: String,
    onCodeChange: (String) -> Unit,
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
    error: String?,
    notice: String? = null,
    onQrDecoded: (address: String, code: String) -> Unit,
    onConnect: () -> Unit
) {
    val colors = LocalRemotersColors.current
    var showQrScanner by remember { mutableStateOf(false) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(colors.canvas)
            .displayCutoutPadding()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = stringResource(R.string.connect_host_section),
                fontSize = 20.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.3).sp,
                color = colors.ink
            )

            CompactSecondaryButton(
                label = stringResource(R.string.action_scan_qr),
                icon = Icons.Rounded.QrCodeScanner,
                onClick = { showQrScanner = true }
            )
        }

        RemotersField(
            value = address,
            onValueChange = onAddressChange,
            label = stringResource(R.string.field_host_address),
            placeholder = stringResource(R.string.field_host_address_placeholder),
            monospace = true,
            keyboardType = KeyboardType.Uri,
            imeAction = ImeAction.Next
        )

        RemotersField(
            value = pairingCode,
            onValueChange = onCodeChange,
            label = stringResource(R.string.field_pairing_code),
            placeholder = stringResource(R.string.field_pairing_code_placeholder),
            monospace = true,
            showPasteButton = true,
            keyboardType = KeyboardType.Ascii,
            imeAction = ImeAction.Done,
            onImeAction = onConnect
        )

        if (error != null) {
            NoticeBanner(message = error, isError = true)
        } else if (notice != null) {
            NoticeBanner(message = notice, isError = false)
        }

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

        CompactPrimaryButton(
            label = stringResource(R.string.action_connect),
            onClick = onConnect,
            height = 46.dp,
            shape = RoundedCornerShape(8.dp),
            modifier = Modifier.fillMaxWidth()
        )
    }

    if (showQrScanner) {
        QrScannerDialog(
            onDecoded = { scannedAddress, scannedCode ->
                showQrScanner = false
                onQrDecoded(scannedAddress, scannedCode)
            },
            onDismiss = { showQrScanner = false }
        )
    }
}
