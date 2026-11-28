package com.remoters.android.ui

import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import com.remoters.android.video.VideoDecoder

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
            controlConnected = true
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
            controlConnected = true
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
