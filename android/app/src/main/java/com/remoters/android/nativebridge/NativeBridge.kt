package com.remoters.android.nativebridge

import android.content.Context

interface SessionCallback {
    fun onReady(viewOnly: Boolean, hdr: Boolean)
    fun onVideoFrame(
        codec: Int,
        keyframe: Boolean,
        rfiRecovery: Boolean,
        width: Int,
        height: Int,
        data: ByteArray,
        hostLatencyUs: Long
    )
    fun onAudioPcm(pcm16Le: ByteArray, sampleRate: Int, channels: Int)
    fun onStatsJson(json: String)
    fun onClosed(error: String?)
    fun onFileTransferProgress(
        transferId: Long,
        fileIndex: Int,
        fileCount: Int,
        bytesSent: Long,
        bytesTotal: Long
    ) = Unit
    fun onFileTransferCompleted(transferId: Long, totalBytes: Long, error: String?) = Unit
    fun onFileBatchReceivedJson(json: String) = Unit
}

object NativeBridge {
    init {
        System.loadLibrary("remoters_android_ffi")
    }

    external fun initAndroidContext(context: Context)
    external fun setFileStagingDir(dir: String)

    external fun accountLogin(serverUrl: String, username: String, password: String): String
    external fun accountLoginWithTotp(
        serverUrl: String,
        username: String,
        password: String,
        totpCode: String?
    ): String

    external fun accountRegister(
        serverUrl: String,
        username: String,
        displayName: String,
        password: String
    ): String

    external fun accountRegisterWithInvite(
        serverUrl: String,
        username: String,
        displayName: String,
        password: String,
        inviteCode: String?
    ): String

    external fun accountMe(serverUrl: String, token: String): String
    external fun accountLogout(serverUrl: String, token: String): String
    external fun accountChangePassword(
        serverUrl: String,
        token: String,
        currentPassword: String,
        newPassword: String
    ): String

    external fun accountListSessions(serverUrl: String, token: String): String
    external fun accountRevokeSession(serverUrl: String, token: String, sessionId: String): String

    external fun accountSetupTotp(serverUrl: String, token: String): String
    external fun accountEnableTotp(serverUrl: String, token: String, code: String): String
    external fun accountDisableTotp(
        serverUrl: String,
        token: String,
        password: String?,
        code: String?
    ): String

    external fun accountListRegistrationInvites(serverUrl: String, token: String): String
    external fun accountCreateRegistrationInvite(
        serverUrl: String,
        token: String,
        maxUses: Int,
        expiresInSecs: Long
    ): String

    external fun accountRevokeRegistrationInvite(
        serverUrl: String,
        token: String,
        inviteId: String
    ): String

    external fun accountListDevices(serverUrl: String, token: String): String
    external fun accountUpdateDevice(
        serverUrl: String,
        token: String,
        deviceId: String,
        payloadJson: String
    ): String

    external fun accountDeleteDevice(serverUrl: String, token: String, deviceId: String): String
    external fun accountSendDeviceCommand(
        serverUrl: String,
        token: String,
        deviceId: String,
        commandType: String,
        payloadJson: String?
    ): String

    external fun accountSendDeviceWol(
        serverUrl: String,
        token: String,
        deviceId: String,
        macAddress: String?,
        broadcastAddr: String?,
        relayViaDeviceId: String?
    ): String

    external fun accountListDeviceShares(serverUrl: String, token: String, deviceId: String): String
    external fun accountCreateDeviceShare(
        serverUrl: String,
        token: String,
        deviceId: String,
        username: String,
        permission: String,
        allowFileTransfer: Boolean,
        requireApproval: Boolean,
        expiresInSecs: Long
    ): String

    external fun accountRevokeDeviceShare(
        serverUrl: String,
        token: String,
        deviceId: String,
        granteeUserId: String
    ): String

    external fun accountListGuestInvites(serverUrl: String, token: String, deviceId: String): String
    external fun accountCreateGuestInvite(
        serverUrl: String,
        token: String,
        deviceId: String,
        label: String?,
        permission: String,
        maxUses: Int,
        expiresInSecs: Long
    ): String

    external fun accountRevokeGuestInvite(
        serverUrl: String,
        token: String,
        deviceId: String,
        inviteId: String
    ): String

    external fun accountListAuditLogs(
        serverUrl: String,
        token: String,
        deviceId: String?,
        limit: Int
    ): String

    external fun discoverNearby(timeoutMs: Int): String
    external fun decodePairingQrLuma(luma: ByteArray, width: Int, height: Int): String
    external fun parsePairingUri(raw: String): String

    external fun sessionStart(
        address: String,
        code: String,
        width: Int,
        height: Int,
        codecPref: Int,       // 0=Auto, 1=H264, 2=HEVC, 3=AV1
        supportedCodecs: Int, // bitmask: 1=H264, 2=HEVC, 4=AV1; 0=all/auto
        hdr: Boolean,
        maxFps: Int,          // 0=Auto, else 60/90/120
        bitrateMbps: Int,     // 0=Auto, else 15..100
        callback: SessionCallback
    ): Long

    external fun sessionStartWithRelay(
        address: String,
        code: String,
        width: Int,
        height: Int,
        codecPref: Int,
        supportedCodecs: Int,
        hdr: Boolean,
        maxFps: Int,
        bitrateMbps: Int,
        accountServerUrl: String?,
        authToken: String?,
        deviceId: String?,
        callback: SessionCallback
    ): Long

    external fun sessionSendPointerMove(handle: Long, x: Int, y: Int)
    external fun sessionSendPointerButton(
        handle: Long,
        x: Int,
        y: Int,
        button: Int,
        down: Boolean
    )

    external fun sessionSendScroll(
        handle: Long,
        x: Int,
        y: Int,
        vertical: Int,
        horizontal: Int
    )

    external fun sessionSendKey(handle: Long, vkCode: Int, down: Boolean)

    external fun sessionSendGamepad(
        handle: Long,
        slot: Int,
        connected: Boolean,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int
    )

    external fun sessionSetBitrate(handle: Long, bitrateMbps: Int)
    external fun sessionSetAudioMuted(handle: Long, muted: Boolean)
    external fun sessionReleaseAll(handle: Long)
    external fun sessionSendFileBatch(handle: Long, transferId: Long, entriesJson: String): Boolean
    external fun sessionStop(handle: Long)
}
