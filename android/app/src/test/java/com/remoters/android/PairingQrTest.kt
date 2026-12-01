package com.remoters.android

import com.remoters.android.ui.DeepLinkPairingFields
import com.remoters.android.ui.JsonParsers
import com.remoters.android.ui.PairingQrPayload
import com.remoters.android.ui.argbPixelsToLuma
import com.remoters.android.ui.computeDecodeSampleSize
import com.remoters.android.ui.extractDeepLinkPairingFields
import com.remoters.android.ui.packYPlaneLuma
import com.remoters.android.ui.parsePairingUriHelper
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer

class PairingQrTest {

    @Test
    fun parsePairingQrResultHandlesSuccessAndFailurePayloads() {
        val okJson = """{"ok":true,"address":"192.168.1.77:47821","code":"ABCD1234EFGH"}"""
        val parsed = JsonParsers.parsePairingQrResult(okJson).getOrThrow()
        assertEquals(PairingQrPayload(address = "192.168.1.77:47821", code = "ABCD1234EFGH"), parsed)

        val errJson = """{"ok":false,"error":"No QR code found in the image."}"""
        val err = JsonParsers.parsePairingQrResult(errJson).exceptionOrNull()
        assertEquals("No QR code found in the image.", err?.message)

        val missingAddr = """{"ok":true,"address":"   ","code":"ABCD"}"""
        assertTrue(JsonParsers.parsePairingQrResult(missingAddr).isFailure)

        val missingCode = """{"ok":true,"address":"192.168.1.77:47821"}"""
        assertTrue(JsonParsers.parsePairingQrResult(missingCode).isFailure)

        assertTrue(JsonParsers.parsePairingQrResult("not-json").isFailure)
    }

    @Test
    fun argbPixelsToLumaConvertsColorsAndCompositesAlphaOverWhite() {
        val pixels = intArrayOf(
            0xFF000000.toInt(), // opaque black -> 0
            0xFFFFFFFF.toInt(), // opaque white -> 255
            0xFFFF0000.toInt(), // pure red -> ~77
            0xFF00FF00.toInt(), // pure green -> ~150
            0xFF0000FF.toInt(), // pure blue -> ~29
            0x00000000,         // transparent -> white (255)
        )
        val luma = argbPixelsToLuma(pixels, width = 3, height = 2)
        assertEquals(6, luma.size)
        assertEquals(0, luma[0].toInt() and 0xFF)
        assertEquals(255, luma[1].toInt() and 0xFF)
        assertEquals(77, luma[2].toInt() and 0xFF)
        assertEquals(149, luma[3].toInt() and 0xFF)
        assertEquals(29, luma[4].toInt() and 0xFF)
        assertEquals(255, luma[5].toInt() and 0xFF)

        // Semi-transparent black (~50% alpha) composited over white -> ~127
        val semiBlack = argbPixelsToLuma(intArrayOf(0x80000000.toInt()), width = 1, height = 1)
        val semiVal = semiBlack[0].toInt() and 0xFF
        assertTrue("Expected semi-transparent black around 127, got $semiVal", semiVal in 125..129)
    }

    @Test
    fun parsePairingUriHelperSupportsConnectAndPairVariantsAndRejectsInvalid() {
        val connectUri = "remoters://connect?address=192.168.1.50%3A47821&code=Code123"
        val connectParsed = parsePairingUriHelper(connectUri).getOrThrow()
        assertEquals("192.168.1.50:47821", connectParsed.address)
        assertEquals("Code123", connectParsed.code)

        val pairAliasUri = "  REMOTERS://PAIR/?utm=1&addr=10.0.0.4&code=Secret99#frag  "
        val pairParsed = parsePairingUriHelper(pairAliasUri).getOrThrow()
        assertEquals("10.0.0.4:47821", pairParsed.address)
        assertEquals("Secret99", pairParsed.code)

        val ipv6NoPort = parsePairingUriHelper("remoters://connect?address=%5B%3A%3A1%5D&code=K1").getOrThrow()
        assertEquals("[::1]:47821", ipv6NoPort.address)

        val ipv6WithPort = parsePairingUriHelper("remoters://connect?address=%5B%3A%3A1%5D%3A48000&code=K1").getOrThrow()
        assertEquals("[::1]:48000", ipv6WithPort.address)

        for (bad in listOf(
            "",
            "https://example.com?address=10.0.0.1:47821&code=abc",
            "remoters://other?address=10.0.0.1:47821&code=abc",
            "remoters://connect",
            "remoters://connect?address=10.0.0.1:47821",
            "remoters://connect?code=abc",
            "remoters://connect?address=10.0.0.1%ZZ&code=abc"
        )) {
            assertTrue("Expected failure for $bad", parsePairingUriHelper(bad).isFailure)
        }

        // Deep link extractor allows partial pre-fill and ignores unrelated URIs
        assertEquals(
            DeepLinkPairingFields(address = "192.168.1.10:47821", code = ""),
            extractDeepLinkPairingFields("remoters://connect?address=192.168.1.10")
        )
        assertNull(extractDeepLinkPairingFields("https://example.com?address=10.0.0.1&code=abc"))
        assertNull(extractDeepLinkPairingFields(null))
    }

    @Test
    fun packYPlaneLumaHandlesTightPaddedAndStridedBuffers() {
        // 1. Tight buffer (pixelStride = 1, rowStride = width)
        val tightBytes = byteArrayOf(1, 2, 3, 4, 5, 6)
        val tightOut = packYPlaneLuma(
            yBuffer = ByteBuffer.wrap(tightBytes),
            width = 3,
            height = 2,
            rowStride = 3,
            pixelStride = 1
        )
        assertArrayEquals(tightBytes, tightOut)

        // 2. Padded rowStride without trailing padding on final row (common Camera2 YUV_420_888 layout)
        // 3x2 image, rowStride = 5 -> row0: [10, 11, 12, pad, pad], row1: [20, 21, 22]
        val paddedNoTail = byteArrayOf(
            10, 11, 12, 99, 99,
            20, 21, 22
        )
        val paddedOut = packYPlaneLuma(
            yBuffer = ByteBuffer.wrap(paddedNoTail),
            width = 3,
            height = 2,
            rowStride = 5,
            pixelStride = 1
        )
        assertArrayEquals(byteArrayOf(10, 11, 12, 20, 21, 22), paddedOut)

        // 3. Non-unit pixelStride = 2, rowStride = 7, non-zero buffer position
        val strided = byteArrayOf(
            127, // skipped prefix byte (position = 1)
            31, 0, 32, 0, 33, 9, 9,
            41, 0, 42, 0, 43
        )
        val buf = ByteBuffer.wrap(strided).apply { position(1) }
        val stridedOut = packYPlaneLuma(
            yBuffer = buf,
            width = 3,
            height = 2,
            rowStride = 7,
            pixelStride = 2
        )
        assertArrayEquals(byteArrayOf(31, 32, 33, 41, 42, 43), stridedOut)
    }

    @Test
    fun computeDecodeSampleSizeBoundsLargeImages() {
        assertEquals(1, computeDecodeSampleSize(1280, 720, maxDim = 1600))
        assertEquals(2, computeDecodeSampleSize(2400, 1800, maxDim = 1600))
        assertEquals(4, computeDecodeSampleSize(4032, 3024, maxDim = 1600))
    }
}
