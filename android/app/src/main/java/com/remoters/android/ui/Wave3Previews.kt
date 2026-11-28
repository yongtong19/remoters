package com.remoters.android.ui

import android.graphics.Bitmap
import android.graphics.Color
import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import com.remoters.android.video.VideoDecoder
import java.io.ByteArrayOutputStream
import java.util.Base64

private fun buildSyntheticQrPngDataUrl(): String {
    val size = 25
    val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
    fun drawFinder(ox: Int, oy: Int) {
        for (dy in 0 until 7) {
            for (dx in 0 until 7) {
                val border = dx == 0 || dx == 6 || dy == 0 || dy == 6
                val center = dx in 2..4 && dy in 2..4
                bmp.setPixel(ox + dx, oy + dy, if (border || center) Color.BLACK else Color.WHITE)
            }
        }
    }
    for (y in 0 until size) {
        for (x in 0 until size) {
            val dark = ((x * 7 + y * 13 + x * y) % 5 == 0) || (x == 6 && y % 2 == 0) || (y == 6 && x % 2 == 0)
            bmp.setPixel(x, y, if (dark) Color.BLACK else Color.WHITE)
        }
    }
    drawFinder(0, 0)
    drawFinder(size - 7, 0)
    drawFinder(0, size - 7)
    val out = ByteArrayOutputStream()
    bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
    val b64 = Base64.getEncoder().encodeToString(out.toByteArray())
    return "data:image/png;base64,$b64"
}

@Preview(name = "Devices_ControlTower", showBackground = true, widthDp = 412, heightDp = 892)
@Composable
fun Wave3DevicesPreview() {
    val fixtureDevices = listOf(
        AccountDevice(
            deviceId = "dev-studio-01",
            name = "Studio Mac Pro",
            platform = "macOS",
            hostAddress = "192.0.2.50:47821",
            pairingCode = "XXXX-XXXX",
            sharing = true,
            viewOnly = false,
            displayLabel = "2560x1440",
            lastSeenUnixMs = 1700000000000L,
            online = true,
            groupName = "Workstations",
            tags = listOf("lab", "gpu"),
            macAddress = "02:00:00:00:00:01",
            metrics = DeviceMetrics(
                cpuPercent = 24f,
                memoryMb = 16384L,
                encoder = "VideoToolbox",
                viewerCount = 1
            ),
            accessRole = "owner",
            requireApproval = true,
            relayAvailable = true,
            controlConnected = true,
            irohEndpointId = "iroh-fixture-studio-01",
            irohRelayUrl = "https://relay.example.invalid"
        ),
        AccountDevice(
            deviceId = "dev-render-02",
            name = "Linux Render Node",
            platform = "Linux",
            hostAddress = "192.0.2.55:47821",
            pairingCode = "XXXX-XXXX",
            sharing = false,
            viewOnly = false,
            displayLabel = "1920x1080",
            lastSeenUnixMs = 1700000000000L,
            online = false,
            groupName = "Workstations",
            tags = listOf("wol"),
            macAddress = "02:00:00:00:00:02",
            accessRole = "owner",
            relayAvailable = false,
            controlConnected = false
        ),
        AccountDevice(
            deviceId = "dev-shared-03",
            name = "Design Workstation",
            platform = "Windows",
            hostAddress = "192.0.2.61:47821",
            pairingCode = "XXXX-XXXX",
            sharing = true,
            viewOnly = true,
            displayLabel = "3840x2160",
            lastSeenUnixMs = 1700000000000L,
            online = true,
            metrics = DeviceMetrics(
                cpuPercent = 18f,
                memoryMb = 8192L,
                encoder = "NVENC",
                viewerCount = 2
            ),
            accessRole = "shared",
            ownerUsername = "bob",
            sharedPermission = "view_only",
            allowFileTransfer = false,
            relayAvailable = true,
            controlConnected = true,
            irohEndpointId = "iroh-fixture-shared-03"
        )
    )

    RemotersTheme(darkTheme = false) {
        MyDevicesTab(
            signedIn = true,
            accountServerUrl = "http://192.0.2.10:8787",
            authToken = "fixture-token",
            devices = fixtureDevices,
            loading = false,
            error = null,
            nearbyHosts = emptyList(),
            nativeDisplaySize = NativeDisplaySize(2400, 1080),
            resolutionChoice = ResolutionChoice.Native,
            onResolutionChange = {},
            codecPref = 0,
            onCodecChange = {},
            hdrEnabled = false,
            onHdrChange = {},
            maxFps = 60,
            onFpsChange = {},
            bitrateMbps = 0,
            onBitrateChange = {},
            framePacingMode = VideoDecoder.FramePacingMode.LOWEST_LATENCY,
            onFramePacingChange = {},
            onRefresh = {},
            onGoAccount = {},
            onConnectDevice = {},
            onDeviceUpdated = {},
            onDeleteDevice = {},
            onSelectNearbyHost = {}
        )
    }
}

@Preview(name = "Account_SignIn_TOTP", showBackground = true, widthDp = 412, heightDp = 892)
@Composable
fun Wave3AccountSignInTotpPreview() {
    RemotersTheme(darkTheme = false) {
        AccountTab(
            session = SavedAccountSession(
                serverUrl = "http://192.0.2.10:8787",
                token = "",
                userId = "",
                username = "alice",
                displayName = ""
            ),
            onSessionUpdated = {},
            onServerUrlChanged = {},
            onSignOut = {},
            initialFormState = AuthFormState(
                isRegisterMode = false,
                totpPromptVisible = true,
                totpCode = "482910"
            )
        )
    }
}

@Preview(name = "Account_SignedIn_Admin", showBackground = true, widthDp = 412, heightDp = 892)
@Composable
fun Wave3AccountSecurityPreview() {
    RemotersTheme(darkTheme = false) {
        AccountTab(
            session = SavedAccountSession(
                serverUrl = "http://192.0.2.10:8787",
                token = "fixture-token",
                userId = "u1",
                username = "alice",
                displayName = "Alice",
                role = "admin",
                totpEnabled = true
            ),
            onSessionUpdated = {},
            onServerUrlChanged = {},
            onSignOut = {}
        )
    }
}

@Preview(name = "Account_2FA_QR_Setup", showBackground = true, widthDp = 412, heightDp = 892)
@Composable
fun Wave4AccountTotpQrPreview() {
    RemotersTheme(darkTheme = false) {
        AccountTab(
            session = SavedAccountSession(
                serverUrl = "http://192.0.2.10:8787",
                token = "fixture-token",
                userId = "u1",
                username = "alice",
                displayName = "Alice",
                role = "admin",
                totpEnabled = false
            ),
            onSessionUpdated = {},
            onServerUrlChanged = {},
            onSignOut = {},
            initialTotpSetup = TotpSetupInfo(
                secret = "JBSWY3DPEHPK3PXP",
                otpauthUri = "otpauth://totp/Remote.rs:alice?secret=JBSWY3DPEHPK3PXP&issuer=Remote.rs",
                qrCodeDataUrl = buildSyntheticQrPngDataUrl()
            )
        )
    }
}
