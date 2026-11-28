package com.remoters.android.ui

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AccountStoreWave3Test {

    @Test
    fun parseAuthSessionSupportsWave3FieldsLegacyDefaultsAndTotpRequired() {
        val wave3Raw = """
            {
              "ok": true,
              "token": "tok_admin",
              "user": {
                "id": "u1",
                "username": "alice",
                "display_name": "Alice",
                "role": "admin",
                "totp_enabled": true
              }
            }
        """.trimIndent()
        val session = JsonParsers.parseAuthSession(wave3Raw, "http://10.0.2.2:8787").getOrThrow()
        assertEquals("tok_admin", session.token)
        assertEquals("admin", session.role)
        assertTrue(session.isAdmin)
        assertTrue(session.totpEnabled)

        val legacyRaw = """
            {
              "ok": true,
              "token": "tok_legacy",
              "user": {
                "id": "u2",
                "username": "bob"
              }
            }
        """.trimIndent()
        val legacy = JsonParsers.parseAuthSession(legacyRaw, "http://10.0.2.2:8787").getOrThrow()
        assertEquals("member", legacy.role)
        assertFalse(legacy.isAdmin)
        assertFalse(legacy.totpEnabled)
        assertEquals("", legacy.displayName)

        val totpErrRaw = """
            {"ok":false,"error":"2FA verification code required.","totp_required":true}
        """.trimIndent()
        val failure = JsonParsers.parseAuthSession(totpErrRaw, "http://10.0.2.2:8787").exceptionOrNull()
        assertTrue(failure is TotpRequiredException)
        assertEquals("2FA verification code required.", failure?.message)
    }

    @Test
    fun authFormStateAutoRevealsTotpOnTotpRequiredAndResetsCleanly() {
        var state = AuthFormState()
        assertFalse(state.totpPromptVisible)

        state = state.onAuthFailure(TotpRequiredException("Enter 6-digit code"), "Fallback")
        assertTrue(state.totpPromptVisible)
        assertFalse(state.isRegisterMode)
        assertEquals("Enter 6-digit code", state.error)

        state = state.copy(totpCode = "123456")
        val registerState = state.switchMode(register = true)
        assertTrue(registerState.isRegisterMode)
        assertFalse(registerState.totpPromptVisible)
        assertEquals("", registerState.totpCode)
        assertNull(registerState.error)

        val cleared = state.onAuthSuccess()
        assertFalse(cleared.totpPromptVisible)
        assertEquals("", cleared.totpCode)
        assertNull(cleared.error)
    }

    @Test
    fun parseDevicesAndGroupAccountDevicesHandleWave3TelemetrySharingAndRelay() {
        val raw = """
            {
              "ok": true,
              "devices": [
                {
                  "device_id": "d1",
                  "name": "Studio Mac",
                  "platform": "macOS",
                  "host_address": "192.168.1.50:47821",
                  "pairing_code": "1111-2222",
                  "sharing": true,
                  "view_only": false,
                  "display_label": "2560x1440",
                  "last_seen_unix_ms": 1700000000,
                  "online": true,
                  "group_name": "Workstations",
                  "tags": ["lab", "gpu"],
                  "mac_address": "AA:BB:CC:DD:EE:FF",
                  "metrics": {
                    "cpu_percent": 27.5,
                    "memory_mb": 16384,
                    "encoder": "VideoToolbox",
                    "viewer_count": 2
                  },
                  "access_role": "owner",
                  "allow_file_transfer": true,
                  "require_approval": true,
                  "relay_available": true,
                  "control_connected": true,
                  "iroh_endpoint_id": "iroh-dev1-node",
                  "iroh_relay_url": "https://relay.example.invalid",
                  "iroh_direct_addrs": ["192.0.2.50:47821"]
                },
                {
                  "device_id": "d2",
                  "name": "Bob Gaming PC",
                  "platform": "Windows",
                  "host_address": null,
                  "pairing_code": "3333-4444",
                  "sharing": true,
                  "view_only": true,
                  "display_label": "1920x1080",
                  "last_seen_unix_ms": 1700000005,
                  "online": true,
                  "access_role": "shared",
                  "owner_username": "bob",
                  "shared_permission": "view_only",
                  "allow_file_transfer": false,
                  "relay_available": true,
                  "control_connected": false
                }
              ]
            }
        """.trimIndent()

        val devices = JsonParsers.parseDevices(raw).getOrThrow()
        assertEquals(2, devices.size)

        val d1 = devices[0]
        assertTrue(d1.isOwner)
        assertEquals("Workstations", d1.groupName)
        assertEquals(listOf("lab", "gpu"), d1.tags)
        assertEquals("AA:BB:CC:DD:EE:FF", d1.macAddress)
        assertEquals(27.5f, d1.metrics?.cpuPercent)
        assertEquals(16384L, d1.metrics?.memoryMb)
        assertEquals("VideoToolbox", d1.metrics?.encoder)
        assertEquals(2, d1.metrics?.viewerCount)
        assertTrue(d1.requireApproval)
        assertTrue(d1.relayAvailable)
        assertTrue(d1.controlConnected)
        assertTrue(d1.hasIroh)
        assertEquals("iroh-dev1-node", d1.irohEndpointId)
        assertEquals("https://relay.example.invalid", d1.irohRelayUrl)
        assertEquals(listOf("192.0.2.50:47821"), d1.irohDirectAddrs)
        assertTrue(d1.canConnect)

        val d2 = devices[1]
        assertTrue(d2.isShared)
        assertFalse(d2.isOwner)
        assertEquals("bob", d2.ownerUsername)
        assertEquals("view_only", d2.effectivePermission)
        assertFalse(d2.allowFileTransfer)
        // Relay-only connect works even when host_address is null!
        assertNull(d2.hostAddress)
        assertTrue(d2.canConnect)

        val groups = groupAccountDevices(devices, "Ungrouped")
        assertEquals(2, groups.size)
        assertEquals("Workstations", groups[0].groupName)
        assertEquals(listOf("d1"), groups[0].devices.map { it.deviceId })
        assertEquals("Ungrouped", groups[1].groupName)
        assertEquals(listOf("d2"), groups[1].devices.map { it.deviceId })
    }

    @Test
    fun parseSecurityControlTowerAndAuditResponses() {
        val sessions = JsonParsers.parseSessions(
            """{"ok":true,"sessions":[{"session_id":"s1","device_label":"Android","ip_address":"10.0.2.2","created_at_unix_ms":100,"last_used_unix_ms":200,"expires_at_unix_ms":300,"current":true}]}"""
        ).getOrThrow()
        assertEquals(1, sessions.size)
        assertTrue(sessions[0].current)
        assertEquals("Android", sessions[0].deviceLabel)

        val totp = JsonParsers.parseTotpSetup(
            """{"ok":true,"secret":"JBSWY3DPEHPK3PXP","otpauth_uri":"otpauth://totp/Remote.rs:alice?secret=JBSWY3DPEHPK3PXP","qr_code_data_url":"data:image/png;base64,iVBORw0KGgo="}"""
        ).getOrThrow()
        assertEquals("JBSWY3DPEHPK3PXP", totp.secret)
        assertEquals("data:image/png;base64,iVBORw0KGgo=", totp.qrCodeDataUrl)
        val decoded = decodeDataUrlBase64Bytes(totp.qrCodeDataUrl)
        assertNotNull(decoded)
        assertEquals(0x89.toByte(), decoded!![0])
        assertEquals('P'.code.toByte(), decoded[1])
        assertNull(decodeDataUrlBase64Bytes("https://not-a-data-url"))
        assertNull(decodeDataUrlBase64Bytes("data:text/plain;base64,aGVsbG8="))
        assertNull(decodeDataUrlBase64Bytes(null))

        val regInvites = JsonParsers.parseRegistrationInvites(
            """{"ok":true,"invites":[{"id":"i1","code":"REG-1234","created_by_user_id":"u1","max_uses":5,"uses_count":1,"created_at_unix_ms":1000}]}"""
        ).getOrThrow()
        assertEquals(1, regInvites.size)
        assertEquals("REG-1234", regInvites[0].code)
        assertFalse(regInvites[0].isRevoked)

        val shares = JsonParsers.parseDeviceShares(
            """{"ok":true,"shares":[{"device_id":"d1","owner_user_id":"u1","grantee_user_id":"u2","grantee_username":"bob","permission":"control","allow_file_transfer":true,"require_approval":false,"created_at_unix_ms":1000}]}"""
        ).getOrThrow()
        assertEquals("bob", shares[0].granteeUsername)
        assertEquals("control", shares[0].permission)

        val guestInvites = JsonParsers.parseGuestInvites(
            """{"ok":true,"invites":[{"id":"g1","code":"GUEST-99","device_id":"d1","label":"Support","permission":"view_only","max_uses":2,"uses_count":0,"expires_at_unix_ms":999999,"created_at_unix_ms":1000}]}"""
        ).getOrThrow()
        assertEquals("Support", guestInvites[0].label)
        assertEquals(
            "http://10.0.2.2:8787/guest/GUEST-99",
            buildGuestShareUrl("http://10.0.2.2:8787/", guestInvites[0].code)
        )

        val logs = JsonParsers.parseAuditLogs(
            """{"ok":true,"logs":[{"id":"a1","actor_username":"alice","device_id":"d1","event_type":"command.rotate_code","source_ip":"10.0.2.2","protocol":"http","created_at_unix_ms":5000}]}"""
        ).getOrThrow()
        assertEquals("command.rotate_code", logs[0].eventType)

        val cmd = JsonParsers.parseDeviceCommandResult(
            """{"ok":true,"message":"Rotated","snapshot":{"device_id":"d1","sharing":true,"view_only":false,"privacy_screen":true,"pairing_code":"9999-8888","display_label":"4K","active_viewers":1}}"""
        ).getOrThrow()
        assertTrue(cmd.ok)
        assertNotNull(cmd.snapshot)
        assertEquals("9999-8888", cmd.snapshot?.pairingCode)
        assertTrue(cmd.snapshot!!.privacyScreen)

        val wol = JsonParsers.parseWolResult(
            """{"ok":true,"sent":true,"mac_address":"AA:BB:CC:DD:EE:FF","via":"direct"}"""
        ).getOrThrow()
        assertTrue(wol.sent)
        assertEquals("direct", wol.via)

        val updateJson = JSONObject(
            JsonParsers.buildUpdateDeviceJson(
                name = " Studio Mac ",
                groupName = " Lab ",
                tags = listOf(" gpu ", "lab", "gpu", ""),
                macAddress = "AA:BB:CC:DD:EE:FF",
                requireApproval = true
            )
        )
        assertEquals("Studio Mac", updateJson.getString("name"))
        assertEquals("Lab", updateJson.getString("group_name"))
        assertEquals(2, updateJson.getJSONArray("tags").length())
        assertTrue(updateJson.getBoolean("require_approval"))
    }
}
