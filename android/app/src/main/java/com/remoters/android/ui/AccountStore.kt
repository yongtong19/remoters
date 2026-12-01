package com.remoters.android.ui

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.util.Base64

class TotpRequiredException(message: String) : IllegalStateException(message)

data class SavedAccountSession(
    val serverUrl: String,
    val token: String,
    val userId: String,
    val username: String,
    val displayName: String,
    val role: String = "member",
    val totpEnabled: Boolean = false
) {
    val isAdmin: Boolean
        get() = role.equals("admin", ignoreCase = true)
}

data class DeviceMetrics(
    val cpuPercent: Float? = null,
    val memoryMb: Long? = null,
    val encoder: String? = null,
    val viewerCount: Int = 0,
    val serviceMode: String? = null,
    val uptimeSecs: Long? = null
)

data class AccountDevice(
    val deviceId: String,
    val name: String,
    val platform: String,
    val hostAddress: String?,
    val pairingCode: String?,
    val sharing: Boolean,
    val viewOnly: Boolean,
    val displayLabel: String,
    val lastSeenUnixMs: Long,
    val online: Boolean,
    val groupName: String? = null,
    val tags: List<String> = emptyList(),
    val macAddress: String? = null,
    val metrics: DeviceMetrics? = null,
    val accessRole: String = "owner",
    val ownerUsername: String? = null,
    val sharedPermission: String? = null,
    val allowFileTransfer: Boolean = true,
    val requireApproval: Boolean = false,
    val relayAvailable: Boolean = false,
    val controlConnected: Boolean = false,
    val irohEndpointId: String? = null,
    val irohRelayUrl: String? = null,
    val irohDirectAddrs: List<String> = emptyList()
) {
    val isShared: Boolean
        get() = accessRole.equals("shared", ignoreCase = true)

    val isOwner: Boolean
        get() = !isShared

    val effectivePermission: String
        get() = sharedPermission ?: if (viewOnly) "view_only" else "control"

    val hasIroh: Boolean
        get() = !irohEndpointId.isNullOrBlank()

    val canConnect: Boolean
        get() = online && sharing && (!hostAddress.isNullOrBlank() || relayAvailable || hasIroh)
}

data class DeviceGroupSection(
    val groupName: String,
    val devices: List<AccountDevice>
)

data class UserSessionRecord(
    val sessionId: String,
    val deviceLabel: String?,
    val ipAddress: String?,
    val createdAtUnixMs: Long,
    val lastUsedUnixMs: Long,
    val expiresAtUnixMs: Long,
    val current: Boolean
)

data class TotpSetupInfo(
    val secret: String,
    val otpauthUri: String,
    val qrCodeDataUrl: String? = null
)

fun decodeDataUrlBase64Bytes(dataUrl: String?): ByteArray? {
    val raw = dataUrl?.trim() ?: return null
    if (!raw.startsWith("data:image/", ignoreCase = true)) return null
    val markerIdx = raw.indexOf(";base64,", ignoreCase = true)
    if (markerIdx < 0) return null
    val payload = raw.substring(markerIdx + ";base64,".length).filterNot { it.isWhitespace() }
    if (payload.isEmpty()) return null
    return runCatching { Base64.getDecoder().decode(payload) }
        .getOrNull()
        ?.takeIf { it.isNotEmpty() }
}

data class RegistrationInviteRecord(
    val id: String,
    val code: String,
    val createdByUserId: String,
    val maxUses: Int,
    val usesCount: Int,
    val expiresAtUnixMs: Long?,
    val revokedAtUnixMs: Long?,
    val createdAtUnixMs: Long
) {
    val isRevoked: Boolean get() = revokedAtUnixMs != null
}

data class DeviceShareRecord(
    val deviceId: String,
    val ownerUserId: String,
    val granteeUserId: String,
    val granteeUsername: String,
    val granteeDisplayName: String?,
    val permission: String,
    val allowFileTransfer: Boolean,
    val requireApproval: Boolean,
    val expiresAtUnixMs: Long?,
    val createdAtUnixMs: Long
)

data class GuestInviteRecord(
    val id: String,
    val code: String,
    val deviceId: String,
    val label: String?,
    val permission: String,
    val maxUses: Int,
    val usesCount: Int,
    val expiresAtUnixMs: Long,
    val revokedAtUnixMs: Long?,
    val createdAtUnixMs: Long
) {
    val isRevoked: Boolean get() = revokedAtUnixMs != null
}

data class AuditLogRecord(
    val id: String,
    val userId: String?,
    val actorUsername: String?,
    val deviceId: String?,
    val eventType: String,
    val sourceIp: String?,
    val protocol: String?,
    val durationMs: Long?,
    val detailsJson: String?,
    val createdAtUnixMs: Long
)

data class HostControlSnapshot(
    val deviceId: String,
    val sharing: Boolean,
    val viewOnly: Boolean,
    val privacyScreen: Boolean,
    val hostAddress: String?,
    val pairingCode: String?,
    val displayLabel: String,
    val activeViewers: Int,
    val metrics: DeviceMetrics?
)

data class DeviceCommandResult(
    val ok: Boolean,
    val message: String?,
    val snapshot: HostControlSnapshot?
)

data class WolResult(
    val sent: Boolean,
    val macAddress: String,
    val via: String
)

data class NearbyHost(
    val instanceId: Long,
    val address: String,
    val hostName: String,
    val platform: String,
    val displayLabel: String,
    val viewOnly: Boolean
)

data class PairingQrPayload(
    val address: String,
    val code: String
)

data class StreamStats(
    val width: Int = 0,
    val height: Int = 0,
    val targetFps: Int = 0,
    val codec: String = "—",
    val hdr: Boolean = false,
    val fps: Double = 0.0,
    val videoBps: Double = 0.0,
    val rttMs: Double = 0.0,
    val rttP95Ms: Double = 0.0,
    val encodeMs: Double = 0.0,
    val encodeP95Ms: Double = 0.0,
    val e2eMs: Double = 0.0,
    val e2eP95Ms: Double = 0.0,
    val jitterMs: Double = 0.0,
    val lostPackets: Long = 0L,
    val udpVideoActive: Boolean = false,
    val supportsRfi: Boolean = false,
    val rfiRecoveryFrames: Long = 0L,
    val fecRecoveredFrames: Long = 0L,
    val fecErasedFrames: Long = 0L,
    val relayed: Boolean = false
)

/**
 * Pure state machine for the Sign-In / Sign-Up form transitions (TOTP auto-reveal, mode switch).
 */
data class AuthFormState(
    val isRegisterMode: Boolean = false,
    val totpPromptVisible: Boolean = false,
    val totpCode: String = "",
    val inviteCode: String = "",
    val error: String? = null
) {
    fun switchMode(register: Boolean): AuthFormState = copy(
        isRegisterMode = register,
        totpPromptVisible = if (register) false else totpPromptVisible,
        totpCode = if (register) "" else totpCode,
        error = null
    )

    fun onAuthFailure(throwable: Throwable, fallbackMessage: String): AuthFormState {
        return if (throwable is TotpRequiredException) {
            copy(
                isRegisterMode = false,
                totpPromptVisible = true,
                error = throwable.message ?: fallbackMessage
            )
        } else {
            copy(error = throwable.message ?: fallbackMessage)
        }
    }

    fun onAuthSuccess(): AuthFormState = copy(
        totpPromptVisible = false,
        totpCode = "",
        inviteCode = "",
        error = null
    )
}

fun groupAccountDevices(
    devices: List<AccountDevice>,
    ungroupedLabel: String
): List<DeviceGroupSection> {
    if (devices.isEmpty()) return emptyList()
    val hasNamedGroup = devices.any { !it.groupName.isNullOrBlank() }
    if (!hasNamedGroup) {
        return listOf(DeviceGroupSection(groupName = "", devices = devices))
    }
    val grouped = linkedMapOf<String, MutableList<AccountDevice>>()
    val ungrouped = mutableListOf<AccountDevice>()
    for (device in devices) {
        val group = device.groupName?.trim().orEmpty()
        if (group.isEmpty()) {
            ungrouped.add(device)
        } else {
            grouped.getOrPut(group) { mutableListOf() }.add(device)
        }
    }
    val sections = grouped.entries
        .sortedBy { it.key.lowercase() }
        .map { DeviceGroupSection(it.key, it.value) }
        .toMutableList()
    if (ungrouped.isNotEmpty()) {
        sections.add(DeviceGroupSection(ungroupedLabel, ungrouped))
    }
    return sections
}

fun buildGuestShareUrl(serverUrl: String, code: String): String {
    val base = serverUrl.trim().trimEnd('/')
    return if (base.isBlank()) code else "$base/guest/${code.trim()}"
}

class AccountPreferences(context: Context) {
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    fun load(): SavedAccountSession {
        return SavedAccountSession(
            serverUrl = prefs.getString(KEY_SERVER_URL, DEFAULT_SERVER_URL) ?: DEFAULT_SERVER_URL,
            token = prefs.getString(KEY_TOKEN, "") ?: "",
            userId = prefs.getString(KEY_USER_ID, "") ?: "",
            username = prefs.getString(KEY_USERNAME, "") ?: "",
            displayName = prefs.getString(KEY_DISPLAY_NAME, "") ?: "",
            role = prefs.getString(KEY_ROLE, "member") ?: "member",
            totpEnabled = prefs.getBoolean(KEY_TOTP_ENABLED, false)
        )
    }

    fun saveSession(session: SavedAccountSession) {
        prefs.edit()
            .putString(KEY_SERVER_URL, session.serverUrl)
            .putString(KEY_TOKEN, session.token)
            .putString(KEY_USER_ID, session.userId)
            .putString(KEY_USERNAME, session.username)
            .putString(KEY_DISPLAY_NAME, session.displayName)
            .putString(KEY_ROLE, session.role)
            .putBoolean(KEY_TOTP_ENABLED, session.totpEnabled)
            .apply()
    }

    fun saveServerUrl(serverUrl: String) {
        prefs.edit().putString(KEY_SERVER_URL, serverUrl).apply()
    }

    fun clearAuth() {
        prefs.edit()
            .remove(KEY_TOKEN)
            .remove(KEY_USER_ID)
            .remove(KEY_USERNAME)
            .remove(KEY_DISPLAY_NAME)
            .remove(KEY_ROLE)
            .remove(KEY_TOTP_ENABLED)
            .apply()
    }

    fun loadLastAddress(): String = prefs.getString(KEY_LAST_ADDRESS, "") ?: ""

    fun saveLastAddress(address: String) {
        prefs.edit().putString(KEY_LAST_ADDRESS, address).apply()
    }

    fun loadResolutionChoice(): String? = prefs.getString(KEY_RESOLUTION_CHOICE, null)

    fun saveResolutionChoice(choiceName: String) {
        prefs.edit().putString(KEY_RESOLUTION_CHOICE, choiceName).apply()
    }

    fun loadInputMode(): String? = prefs.getString(KEY_INPUT_MODE, null)

    fun saveInputMode(modeName: String) {
        prefs.edit().putString(KEY_INPUT_MODE, modeName).apply()
    }

    fun loadQuickShortcutIds(): List<String>? {
        val raw = prefs.getString(KEY_QUICK_SHORTCUTS, null)?.trim().orEmpty()
        if (raw.isEmpty()) return null
        return raw.split(',').map { it.trim() }.filter { it.isNotEmpty() }.ifEmpty { null }
    }

    fun saveQuickShortcutIds(ids: List<String>) {
        val serialized = ids.map { it.trim() }.filter { it.isNotEmpty() }.distinct().joinToString(",")
        prefs.edit().putString(KEY_QUICK_SHORTCUTS, serialized).apply()
    }

    companion object {
        private const val PREFS_NAME = "remoters_account_prefs"
        const val DEFAULT_SERVER_URL = "http://127.0.0.1:8787"
        private const val KEY_SERVER_URL = "server_url"
        private const val KEY_TOKEN = "token"
        private const val KEY_USER_ID = "user_id"
        private const val KEY_USERNAME = "username"
        private const val KEY_DISPLAY_NAME = "display_name"
        private const val KEY_ROLE = "role"
        private const val KEY_TOTP_ENABLED = "totp_enabled"
        private const val KEY_LAST_ADDRESS = "last_address"
        private const val KEY_RESOLUTION_CHOICE = "resolution_choice"
        private const val KEY_INPUT_MODE = "input_mode"
        private const val KEY_QUICK_SHORTCUTS = "quick_shortcuts"
    }
}

object JsonParsers {
    private fun JSONObject.optNonBlankString(key: String): String? {
        if (isNull(key)) return null
        return optString(key, "").trim().ifBlank { null }
    }

    private fun JSONObject.optNullableLong(key: String): Long? {
        return if (!has(key) || isNull(key)) null else optLong(key)
    }

    private fun parseMetrics(obj: JSONObject?): DeviceMetrics? {
        if (obj == null) return null
        val cpu = if (obj.has("cpu_percent") && !obj.isNull("cpu_percent")) {
            obj.optDouble("cpu_percent", Double.NaN).takeIf { it.isFinite() }?.toFloat()
        } else {
            null
        }
        return DeviceMetrics(
            cpuPercent = cpu,
            memoryMb = obj.optNullableLong("memory_mb"),
            encoder = obj.optNonBlankString("encoder"),
            viewerCount = obj.optInt("viewer_count", 0),
            serviceMode = obj.optNonBlankString("service_mode"),
            uptimeSecs = obj.optNullableLong("uptime_secs")
        )
    }

    private fun parseDeviceItem(item: JSONObject): AccountDevice {
        val tagsArr = item.optJSONArray("tags")
        val tags = if (tagsArr != null) {
            buildList(tagsArr.length()) {
                for (j in 0 until tagsArr.length()) {
                    val tag = tagsArr.optString(j, "").trim()
                    if (tag.isNotEmpty()) add(tag)
                }
            }
        } else {
            emptyList()
        }
        val accessRole = item.optNonBlankString("access_role") ?: "owner"
        val viewOnly = item.optBoolean("view_only", false)
        val sharedPermission = item.optNonBlankString("shared_permission")
            ?: if (accessRole.equals("shared", ignoreCase = true)) {
                if (viewOnly) "view_only" else "control"
            } else {
                null
            }
        val irohEndpointId = item.optNonBlankString("iroh_endpoint_id")
        val irohRelayUrl = item.optNonBlankString("iroh_relay_url")
        val irohDirectArr = item.optJSONArray("iroh_direct_addrs")
        val irohDirectAddrs = if (irohDirectArr != null) {
            buildList(irohDirectArr.length()) {
                for (j in 0 until irohDirectArr.length()) {
                    val addr = irohDirectArr.optString(j, "").trim()
                    if (addr.isNotEmpty()) add(addr)
                }
            }
        } else {
            emptyList()
        }
        return AccountDevice(
            deviceId = item.optString("device_id", ""),
            name = item.optString("name", "Device"),
            platform = item.optString("platform", "Desktop"),
            hostAddress = item.optNonBlankString("host_address"),
            pairingCode = item.optNonBlankString("pairing_code"),
            sharing = item.optBoolean("sharing", false),
            viewOnly = viewOnly,
            displayLabel = item.optString("display_label", ""),
            lastSeenUnixMs = item.optLong("last_seen_unix_ms", 0L),
            online = item.optBoolean("online", false),
            groupName = item.optNonBlankString("group_name"),
            tags = tags,
            macAddress = item.optNonBlankString("mac_address"),
            metrics = parseMetrics(item.optJSONObject("metrics")),
            accessRole = accessRole,
            ownerUsername = item.optNonBlankString("owner_username"),
            sharedPermission = sharedPermission,
            allowFileTransfer = item.optBoolean("allow_file_transfer", true),
            requireApproval = item.optBoolean("require_approval", false),
            relayAvailable = item.optBoolean("relay_available", false) || !irohEndpointId.isNullOrBlank(),
            controlConnected = item.optBoolean("control_connected", false),
            irohEndpointId = irohEndpointId,
            irohRelayUrl = irohRelayUrl,
            irohDirectAddrs = irohDirectAddrs
        )
    }

    fun parseAuthSession(raw: String, serverUrl: String): Result<SavedAccountSession> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                val msg = obj.optString("error", "Authentication failed")
                if (obj.optBoolean("totp_required", false)) {
                    throw TotpRequiredException(msg)
                }
                error(msg)
            }
            val token = obj.getString("token")
            val user = obj.getJSONObject("user")
            SavedAccountSession(
                serverUrl = serverUrl,
                token = token,
                userId = user.optString("id", ""),
                username = user.optString("username", ""),
                displayName = user.optNonBlankString("display_name") ?: "",
                role = user.optNonBlankString("role") ?: "member",
                totpEnabled = user.optBoolean("totp_enabled", false)
            )
        }
    }

    fun parseUserProfile(raw: String, existing: SavedAccountSession): Result<SavedAccountSession> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to fetch profile"))
            }
            val user = obj.getJSONObject("user")
            existing.copy(
                userId = user.optString("id", existing.userId),
                username = user.optString("username", existing.username),
                displayName = user.optNonBlankString("display_name") ?: existing.displayName,
                role = user.optNonBlankString("role") ?: "member",
                totpEnabled = user.optBoolean("totp_enabled", false)
            )
        }
    }

    fun parseDevice(raw: String): Result<AccountDevice> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to update device"))
            }
            parseDeviceItem(obj.getJSONObject("device"))
        }
    }

    fun parseDevices(raw: String): Result<List<AccountDevice>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to list devices"))
            }
            val array = obj.optJSONArray("devices") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    add(parseDeviceItem(array.getJSONObject(i)))
                }
            }
        }
    }

    fun parseOkResult(raw: String, fallbackError: String = "Request failed"): Result<Unit> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", fallbackError))
            }
        }
    }

    fun parseDeleteResult(raw: String): Result<Unit> =
        parseOkResult(raw, "Failed to remove device")

    fun parseSessions(raw: String): Result<List<UserSessionRecord>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to list sessions"))
            }
            val array = obj.optJSONArray("sessions") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    val item = array.getJSONObject(i)
                    add(
                        UserSessionRecord(
                            sessionId = item.optString("session_id", ""),
                            deviceLabel = item.optNonBlankString("device_label"),
                            ipAddress = item.optNonBlankString("ip_address"),
                            createdAtUnixMs = item.optLong("created_at_unix_ms", 0L),
                            lastUsedUnixMs = item.optLong("last_used_unix_ms", 0L),
                            expiresAtUnixMs = item.optLong("expires_at_unix_ms", 0L),
                            current = item.optBoolean("current", false)
                        )
                    )
                }
            }
        }
    }

    fun parseTotpSetup(raw: String): Result<TotpSetupInfo> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to set up 2FA"))
            }
            TotpSetupInfo(
                secret = obj.getString("secret"),
                otpauthUri = obj.getString("otpauth_uri"),
                qrCodeDataUrl = obj.optNonBlankString("qr_code_data_url")
            )
        }
    }

    private fun parseRegistrationInviteItem(item: JSONObject): RegistrationInviteRecord {
        return RegistrationInviteRecord(
            id = item.optString("id", ""),
            code = item.optString("code", ""),
            createdByUserId = item.optString("created_by_user_id", ""),
            maxUses = item.optInt("max_uses", 1),
            usesCount = item.optInt("uses_count", 0),
            expiresAtUnixMs = item.optNullableLong("expires_at_unix_ms"),
            revokedAtUnixMs = item.optNullableLong("revoked_at_unix_ms"),
            createdAtUnixMs = item.optLong("created_at_unix_ms", 0L)
        )
    }

    fun parseRegistrationInvites(raw: String): Result<List<RegistrationInviteRecord>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to load registration invites"))
            }
            val array = obj.optJSONArray("invites") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    add(parseRegistrationInviteItem(array.getJSONObject(i)))
                }
            }
        }
    }

    fun parseRegistrationInvite(raw: String): Result<RegistrationInviteRecord> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to create registration invite"))
            }
            parseRegistrationInviteItem(obj.getJSONObject("invite"))
        }
    }

    private fun parseDeviceShareItem(item: JSONObject): DeviceShareRecord {
        return DeviceShareRecord(
            deviceId = item.optString("device_id", ""),
            ownerUserId = item.optString("owner_user_id", ""),
            granteeUserId = item.optString("grantee_user_id", ""),
            granteeUsername = item.optString("grantee_username", ""),
            granteeDisplayName = item.optNonBlankString("grantee_display_name"),
            permission = item.optString("permission", "view_only"),
            allowFileTransfer = item.optBoolean("allow_file_transfer", false),
            requireApproval = item.optBoolean("require_approval", false),
            expiresAtUnixMs = item.optNullableLong("expires_at_unix_ms"),
            createdAtUnixMs = item.optLong("created_at_unix_ms", 0L)
        )
    }

    fun parseDeviceShares(raw: String): Result<List<DeviceShareRecord>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to load device shares"))
            }
            val array = obj.optJSONArray("shares") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    add(parseDeviceShareItem(array.getJSONObject(i)))
                }
            }
        }
    }

    fun parseDeviceShare(raw: String): Result<DeviceShareRecord> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to share device"))
            }
            parseDeviceShareItem(obj.getJSONObject("share"))
        }
    }

    private fun parseGuestInviteItem(item: JSONObject): GuestInviteRecord {
        return GuestInviteRecord(
            id = item.optString("id", ""),
            code = item.optString("code", ""),
            deviceId = item.optString("device_id", ""),
            label = item.optNonBlankString("label"),
            permission = item.optString("permission", "view_only"),
            maxUses = item.optInt("max_uses", 1),
            usesCount = item.optInt("uses_count", 0),
            expiresAtUnixMs = item.optLong("expires_at_unix_ms", 0L),
            revokedAtUnixMs = item.optNullableLong("revoked_at_unix_ms"),
            createdAtUnixMs = item.optLong("created_at_unix_ms", 0L)
        )
    }

    fun parseGuestInvites(raw: String): Result<List<GuestInviteRecord>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to load guest links"))
            }
            val array = obj.optJSONArray("invites") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    add(parseGuestInviteItem(array.getJSONObject(i)))
                }
            }
        }
    }

    fun parseGuestInvite(raw: String): Result<GuestInviteRecord> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to create guest link"))
            }
            parseGuestInviteItem(obj.getJSONObject("invite"))
        }
    }

    fun parseAuditLogs(raw: String): Result<List<AuditLogRecord>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Failed to load audit logs"))
            }
            val array = obj.optJSONArray("logs") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    val item = array.getJSONObject(i)
                    val details = if (!item.has("details") || item.isNull("details")) {
                        null
                    } else {
                        item.opt("details")?.toString()
                    }
                    add(
                        AuditLogRecord(
                            id = item.optString("id", ""),
                            userId = item.optNonBlankString("user_id"),
                            actorUsername = item.optNonBlankString("actor_username"),
                            deviceId = item.optNonBlankString("device_id"),
                            eventType = item.optString("event_type", ""),
                            sourceIp = item.optNonBlankString("source_ip"),
                            protocol = item.optNonBlankString("protocol"),
                            durationMs = item.optNullableLong("duration_ms"),
                            detailsJson = details,
                            createdAtUnixMs = item.optLong("created_at_unix_ms", 0L)
                        )
                    )
                }
            }
        }
    }

    fun parseDeviceCommandResult(raw: String): Result<DeviceCommandResult> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", obj.optString("message", "Remote command failed")))
            }
            val snapObj = obj.optJSONObject("snapshot")
            val snapshot = snapObj?.let { s ->
                HostControlSnapshot(
                    deviceId = s.optString("device_id", ""),
                    sharing = s.optBoolean("sharing", false),
                    viewOnly = s.optBoolean("view_only", false),
                    privacyScreen = s.optBoolean("privacy_screen", false),
                    hostAddress = s.optNonBlankString("host_address"),
                    pairingCode = s.optNonBlankString("pairing_code"),
                    displayLabel = s.optString("display_label", ""),
                    activeViewers = s.optInt("active_viewers", 0),
                    metrics = parseMetrics(s.optJSONObject("metrics"))
                )
            }
            DeviceCommandResult(
                ok = true,
                message = obj.optNonBlankString("message"),
                snapshot = snapshot
            )
        }
    }

    fun parseWolResult(raw: String): Result<WolResult> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Wake-on-LAN failed"))
            }
            WolResult(
                sent = obj.optBoolean("sent", false),
                macAddress = obj.optString("mac_address", ""),
                via = obj.optString("via", "direct")
            )
        }
    }

    fun buildUpdateDeviceJson(
        name: String? = null,
        groupName: String? = null,
        tags: List<String>? = null,
        macAddress: String? = null,
        requireApproval: Boolean? = null
    ): String {
        val obj = JSONObject()
        if (name != null) obj.put("name", name.trim())
        if (groupName != null) obj.put("group_name", groupName.trim())
        if (tags != null) {
            val arr = JSONArray()
            tags.map { it.trim() }.filter { it.isNotEmpty() }.distinct().forEach { arr.put(it) }
            obj.put("tags", arr)
        }
        if (macAddress != null) obj.put("mac_address", macAddress.trim())
        if (requireApproval != null) obj.put("require_approval", requireApproval)
        return obj.toString()
    }

    fun parseNearbyHosts(raw: String): Result<List<NearbyHost>> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optString("error", "Discovery failed"))
            }
            val array = obj.optJSONArray("hosts") ?: return@runCatching emptyList()
            buildList(array.length()) {
                for (i in 0 until array.length()) {
                    val item = array.getJSONObject(i)
                    add(
                        NearbyHost(
                            instanceId = item.optLong("instance_id", 0L),
                            address = item.optString("address", ""),
                            hostName = item.optString("host_name", "Host"),
                            platform = item.optString("platform", "Desktop"),
                            displayLabel = item.optString("display_label", ""),
                            viewOnly = item.optBoolean("view_only", false)
                        )
                    )
                }
            }
        }
    }

    fun parseStats(raw: String): StreamStats? {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", true)) return null
            StreamStats(
                width = obj.optInt("width", 0),
                height = obj.optInt("height", 0),
                targetFps = obj.optInt("targetFps", 0),
                codec = obj.optString("codec", "—"),
                hdr = obj.optBoolean("hdr", false),
                fps = obj.optDouble("fps", 0.0),
                videoBps = obj.optDouble("videoBps", 0.0),
                rttMs = obj.optDouble("rttMs", 0.0),
                rttP95Ms = obj.optDouble("rttP95Ms", 0.0),
                encodeMs = obj.optDouble("encodeMs", 0.0),
                encodeP95Ms = obj.optDouble("encodeP95Ms", 0.0),
                e2eMs = obj.optDouble("e2eMs", 0.0),
                e2eP95Ms = obj.optDouble("e2eP95Ms", 0.0),
                jitterMs = obj.optDouble("jitterMs", 0.0),
                lostPackets = obj.optLong("lostPackets", 0L),
                udpVideoActive = obj.optBoolean("udpVideoActive", false),
                supportsRfi = obj.optBoolean("supportsRfi", false),
                rfiRecoveryFrames = obj.optLong("rfiRecoveryFrames", 0L),
                fecRecoveredFrames = obj.optLong("fecRecoveredFrames", 0L),
                fecErasedFrames = obj.optLong("fecErasedFrames", 0L),
                relayed = obj.optBoolean("relayed", false)
            )
        }.getOrNull()
    }

    fun parsePairingQrResult(raw: String): Result<PairingQrPayload> {
        return runCatching {
            val obj = JSONObject(raw)
            if (!obj.optBoolean("ok", false)) {
                error(obj.optNonBlankString("error") ?: "Failed to decode pairing QR code.")
            }
            val address = obj.optNonBlankString("address")
                ?: error("Decoded pairing payload is missing address.")
            val code = obj.optNonBlankString("code")
                ?: error("Decoded pairing payload is missing pairing code.")
            PairingQrPayload(address = address, code = code)
        }
    }
}
