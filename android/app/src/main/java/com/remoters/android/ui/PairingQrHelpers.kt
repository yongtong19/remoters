package com.remoters.android.ui

import java.nio.ByteBuffer

internal data class DeepLinkPairingFields(
    val address: String,
    val code: String
)

/**
 * Pure-Kotlin parser for `remoters://connect?...` and `remoters://pair?...` pairing URIs.
 * Accepts both `address` and `addr` query keys and normalizes host addresses without a port to `:47821`.
 */
internal fun parsePairingUriHelper(raw: String): Result<PairingQrPayload> = runCatching {
    val parsed = parsePairingUriComponents(raw).getOrThrow()
    val address = parsed.address.ifBlank {
        error("Pairing URI is missing the `address` parameter.")
    }
    val code = parsed.code.ifBlank {
        error("Pairing URI is missing the `code` parameter.")
    }
    PairingQrPayload(address = address, code = code)
}

/**
 * Extracts `address` / `code` from an incoming deep-link URI string for pre-filling the Connect
 * form without requiring both fields to be present. Returns `null` for unrelated or invalid URIs.
 */
internal fun extractDeepLinkPairingFields(rawUri: String?): DeepLinkPairingFields? {
    val raw = rawUri?.trim().orEmpty()
    if (raw.isEmpty()) return null
    val parsed = parsePairingUriComponents(raw).getOrNull() ?: return null
    if (parsed.address.isBlank() && parsed.code.isBlank()) return null
    return parsed
}

private fun parsePairingUriComponents(raw: String): Result<DeepLinkPairingFields> = runCatching {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) {
        error("Empty pairing URI.")
    }

    val withoutFragment = trimmed.substringBefore('#')
    val schemeEnd = withoutFragment.indexOf("://")
    if (schemeEnd < 0) {
        error("Pairing URI must start with remoters://.")
    }
    val scheme = withoutFragment.substring(0, schemeEnd)
    if (!scheme.equals("remoters", ignoreCase = true)) {
        error("Unsupported URI scheme `$scheme`.")
    }

    val rest = withoutFragment.substring(schemeEnd + 3)
    val queryStart = rest.indexOf('?')
    if (queryStart < 0) {
        error("Pairing URI is missing query parameters.")
    }
    val host = rest.substring(0, queryStart).trimEnd('/')
    if (!host.equals("connect", ignoreCase = true) && !host.equals("pair", ignoreCase = true)) {
        error("Unsupported pairing URI host `$host`.")
    }

    val query = rest.substring(queryStart + 1)
    var addressParam: String? = null
    var addrAliasParam: String? = null
    var codeParam: String? = null

    for (pair in query.split('&')) {
        if (pair.isEmpty()) continue
        val eqIdx = pair.indexOf('=')
        val rawKey = if (eqIdx >= 0) pair.substring(0, eqIdx) else pair
        val rawVal = if (eqIdx >= 0) pair.substring(eqIdx + 1) else ""
        val key = percentDecodeUtf8(rawKey)
        val value = percentDecodeUtf8(rawVal).trim()
        if (value.isEmpty()) continue
        when (key) {
            "address" -> if (addressParam == null) addressParam = value
            "addr" -> if (addrAliasParam == null) addrAliasParam = value
            "code" -> if (codeParam == null) codeParam = value
        }
    }

    val rawAddress = addressParam ?: addrAliasParam ?: ""
    val normalizedAddress = if (rawAddress.isNotEmpty()) normalizePairingEndpoint(rawAddress) else ""
    DeepLinkPairingFields(
        address = normalizedAddress,
        code = codeParam.orEmpty()
    )
}

internal fun normalizePairingEndpoint(raw: String): String {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return ""
    if (trimmed.startsWith('[')) {
        val closeIdx = trimmed.indexOf(']')
        if (closeIdx > 0) {
            val afterBracket = trimmed.substring(closeIdx + 1)
            return if (afterBracket.startsWith(':')) trimmed else "$trimmed:47821"
        }
    }
    return normalizeHostAddress(trimmed)
}

private fun percentDecodeUtf8(input: String): String {
    if (!input.contains('%')) return input
    val src = input.encodeToByteArray()
    val out = ByteArray(src.size)
    var outLen = 0
    var i = 0
    while (i < src.size) {
        val b = src[i]
        if (b == '%'.code.toByte()) {
            if (i + 2 >= src.size) {
                error("Truncated percent-escape in pairing URI.")
            }
            val hi = hexNibbleValue(src[i + 1]) ?: error("Invalid hex escape in pairing URI.")
            val lo = hexNibbleValue(src[i + 2]) ?: error("Invalid hex escape in pairing URI.")
            out[outLen++] = ((hi shl 4) or lo).toByte()
            i += 3
        } else {
            out[outLen++] = b
            i += 1
        }
    }
    return out.decodeToString(startIndex = 0, endIndex = outLen)
}

private fun hexNibbleValue(byte: Byte): Int? {
    val c = byte.toInt() and 0xFF
    return when (c) {
        in '0'.code..'9'.code -> c - '0'.code
        in 'a'.code..'f'.code -> c - 'a'.code + 10
        in 'A'.code..'F'.code -> c - 'A'.code + 10
        else -> null
    }
}

/**
 * Converts ARGB_8888 pixel integers into a contiguous 8-bit grayscale luma buffer (`width * height`),
 * compositing semi-transparent or transparent pixels over a white background so transparent QR PNGs
 * remain readable.
 */
internal fun argbPixelsToLuma(pixels: IntArray, width: Int, height: Int): ByteArray {
    require(width > 0 && height > 0) { "Image dimensions must be positive." }
    val expectedSize = width.toLong() * height.toLong()
    require(expectedSize <= Int.MAX_VALUE && pixels.size >= expectedSize.toInt()) {
        "Pixel array length (${pixels.size}) is smaller than ${width}x${height}."
    }
    val total = expectedSize.toInt()
    val luma = ByteArray(total)
    for (i in 0 until total) {
        val argb = pixels[i]
        val a = (argb ushr 24) and 0xFF
        if (a == 0) {
            luma[i] = 0xFF.toByte()
            continue
        }
        val r = (argb ushr 16) and 0xFF
        val g = (argb ushr 8) and 0xFF
        val b = argb and 0xFF
        val gray = (77 * r + 150 * g + 29 * b + 128) ushr 8
        val composited = if (a == 255) {
            gray
        } else {
            (gray * a + 255 * (255 - a) + 127) / 255
        }
        luma[i] = composited.coerceIn(0, 255).toByte()
    }
    return luma
}

/**
 * Copies the Y plane from a Camera2 `ImageFormat.YUV_420_888` `Image.Plane` buffer into a tightly
 * packed `width * height` grayscale buffer, respecting `rowStride` and `pixelStride`.
 */
internal fun packYPlaneLuma(
    yBuffer: ByteBuffer,
    width: Int,
    height: Int,
    rowStride: Int,
    pixelStride: Int
): ByteArray {
    require(width > 0 && height > 0) { "Image dimensions must be positive." }
    require(pixelStride > 0) { "pixelStride must be positive." }
    val minRowBytes = (width - 1) * pixelStride + 1
    require(rowStride >= minRowBytes) {
        "rowStride ($rowStride) is smaller than required row span ($minRowBytes)."
    }

    val dup = yBuffer.duplicate()
    val basePos = dup.position()
    val requiredLimit = basePos + (height - 1) * rowStride + minRowBytes
    require(dup.limit() >= requiredLimit) {
        "Y-plane buffer limit (${dup.limit()}) is smaller than required ($requiredLimit)."
    }

    val out = ByteArray(width * height)
    if (pixelStride == 1 && rowStride == width) {
        dup.get(out, 0, out.size)
        return out
    }

    if (pixelStride == 1) {
        for (row in 0 until height) {
            dup.position(basePos + row * rowStride)
            dup.get(out, row * width, width)
        }
        return out
    }

    for (row in 0 until height) {
        val rowStart = basePos + row * rowStride
        val dstRowStart = row * width
        for (col in 0 until width) {
            out[dstRowStart + col] = dup.get(rowStart + col * pixelStride)
        }
    }
    return out
}

/**
 * Computes a power-of-two `BitmapFactory.Options.inSampleSize` so the decoded image fits within
 * `maxDim` along its longer edge without excessive memory allocation.
 */
internal fun computeDecodeSampleSize(srcWidth: Int, srcHeight: Int, maxDim: Int = 1600): Int {
    if (srcWidth <= 0 || srcHeight <= 0 || maxDim <= 0) return 1
    var sampleSize = 1
    while ((srcWidth / sampleSize) > maxDim || (srcHeight / sampleSize) > maxDim) {
        sampleSize *= 2
    }
    return sampleSize
}
