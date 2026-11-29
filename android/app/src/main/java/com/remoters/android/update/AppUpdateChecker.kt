package com.remoters.android.update

import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL

enum class UpdateMirror(val displayName: String) {
    CNB("CNB.cool"),
    GITHUB("GitHub")
}

data class SemVer(
    val major: Int,
    val minor: Int,
    val patch: Int,
    val prerelease: List<String> = emptyList()
) : Comparable<SemVer> {

    override fun compareTo(other: SemVer): Int {
        if (major != other.major) return major.compareTo(other.major)
        if (minor != other.minor) return minor.compareTo(other.minor)
        if (patch != other.patch) return patch.compareTo(other.patch)
        if (prerelease.isEmpty() && other.prerelease.isEmpty()) return 0
        if (prerelease.isEmpty()) return 1
        if (other.prerelease.isEmpty()) return -1
        val limit = minOf(prerelease.size, other.prerelease.size)
        for (i in 0 until limit) {
            val a = prerelease[i]
            val b = other.prerelease[i]
            if (a == b) continue
            val aNum = a.toLongOrNull()
            val bNum = b.toLongOrNull()
            return when {
                aNum != null && bNum != null -> aNum.compareTo(bNum)
                aNum != null -> -1
                bNum != null -> 1
                else -> a.compareTo(b)
            }
        }
        return prerelease.size.compareTo(other.prerelease.size)
    }

    override fun toString(): String {
        val core = "$major.$minor.$patch"
        return if (prerelease.isEmpty()) core else "$core-${prerelease.joinToString(".")}"
    }

    companion object {
        fun parse(raw: String?): SemVer? {
            val cleaned = raw?.trim()?.removePrefix("v")?.removePrefix("V")?.trim().orEmpty()
            if (cleaned.isEmpty()) return null
            val withoutBuild = cleaned.substringBefore('+')
            val dashIndex = withoutBuild.indexOf('-')
            val corePart = if (dashIndex >= 0) withoutBuild.substring(0, dashIndex) else withoutBuild
            val prePart = if (dashIndex >= 0) withoutBuild.substring(dashIndex + 1) else ""
            val segments = corePart.split('.')
            if (segments.size < 2 || segments.size > 3) return null
            val major = segments[0].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            val minor = segments[1].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            val patch = if (segments.size == 3) {
                segments[2].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            } else {
                0
            }
            val prerelease = if (prePart.isBlank()) {
                emptyList()
            } else {
                prePart.split('.').map { it.trim() }.filter { it.isNotEmpty() }
            }
            return SemVer(major, minor, patch, prerelease)
        }
    }
}

data class ParsedReleaseMetadata(
    val version: SemVer,
    val tagName: String,
    val releaseNotes: String,
    val apkFileName: String,
    val apkDownloadUrl: String,
    val apkSizeBytes: Long,
    val sha256SumsUrl: String?,
    val mirror: UpdateMirror
)

data class AppUpdateRelease(
    val version: String,
    val tagName: String,
    val releaseNotes: String,
    val apkFileName: String,
    val apkDownloadUrl: String,
    val sha256: String,
    val mirror: UpdateMirror,
    val assetSizeBytes: Long = 0L
)

sealed interface UpdateCheckResult {
    data class UpToDate(val currentVersion: String, val latestVersion: String) : UpdateCheckResult
    data class UpdateAvailable(val release: AppUpdateRelease) : UpdateCheckResult
    data class Error(val message: String) : UpdateCheckResult
}

object AppUpdateChecker {
    // Public unauthenticated CNB JSON endpoint (`api.cnb.cool` requires auth and returns 401)
    const val CNB_LATEST_RELEASE_URL =
        "https://cnb.cool/yongtong.me/remote.rs/-/releases/latest"
    const val GITHUB_LATEST_RELEASE_URL =
        "https://api.github.com/repos/yongtong19/remoters/releases/latest"
    private const val CNB_ORIGIN = "https://cnb.cool"
    private const val CNB_REPO_PATH = "/yongtong.me/remote.rs"
    private const val SHA256_SUMS_NAME = "SHA256SUMS.txt"
    private const val MAX_REDIRECTS = 6
    private const val CONNECT_TIMEOUT_MS = 7_000
    private const val READ_TIMEOUT_MS = 12_000
    private const val MAX_TEXT_RESPONSE_BYTES = 2 * 1024 * 1024
    private val SHA256_HEX_REGEX = Regex("^[0-9a-fA-F]{64}$")

    fun expectedApkName(version: SemVer): String = "Remote.rs-$version-android.apk"

    fun checkForUpdate(
        currentVersion: String,
        httpGetText: (String) -> Result<String> = { url -> fetchText(url, currentVersion) }
    ): UpdateCheckResult {
        val currentSemVer = SemVer.parse(currentVersion)
            ?: return UpdateCheckResult.Error("Invalid installed version: $currentVersion")

        val endpoints = listOf(
            UpdateMirror.CNB to CNB_LATEST_RELEASE_URL,
            UpdateMirror.GITHUB to GITHUB_LATEST_RELEASE_URL
        )

        var lastError: String? = null
        for ((mirror, url) in endpoints) {
            val jsonResult = httpGetText(url)
            val body = jsonResult.getOrNull()
            if (body == null) {
                val err = jsonResult.exceptionOrNull()
                lastError = "${mirror.displayName}: ${err?.message ?: "network error"}"
                continue
            }
            val parsed = parseReleaseMetadataJson(body, mirror)
            if (parsed == null) {
                lastError = "${mirror.displayName}: release missing Android APK asset"
                continue
            }
            if (parsed.version <= currentSemVer) {
                return UpdateCheckResult.UpToDate(
                    currentVersion = currentSemVer.toString(),
                    latestVersion = parsed.version.toString()
                )
            }
            val sumsUrl = parsed.sha256SumsUrl
            if (sumsUrl.isNullOrBlank()) {
                lastError = "${mirror.displayName}: release missing $SHA256_SUMS_NAME"
                continue
            }
            val sumsResult = httpGetText(sumsUrl)
            val sumsText = sumsResult.getOrNull()
            if (sumsText == null) {
                val err = sumsResult.exceptionOrNull()
                lastError = "${mirror.displayName}: failed to fetch checksums (${err?.message ?: "error"})"
                continue
            }
            val expectedHash = parseSha256ForFile(sumsText, parsed.apkFileName)
            if (expectedHash == null) {
                lastError = "${mirror.displayName}: checksum missing for ${parsed.apkFileName}"
                continue
            }
            return UpdateCheckResult.UpdateAvailable(
                AppUpdateRelease(
                    version = parsed.version.toString(),
                    tagName = parsed.tagName,
                    releaseNotes = parsed.releaseNotes,
                    apkFileName = parsed.apkFileName,
                    apkDownloadUrl = parsed.apkDownloadUrl,
                    sha256 = expectedHash,
                    mirror = mirror,
                    assetSizeBytes = parsed.apkSizeBytes
                )
            )
        }

        return UpdateCheckResult.Error(lastError ?: "Unable to check for updates.")
    }

    fun parseReleaseMetadataJson(
        rawJson: String,
        mirror: UpdateMirror
    ): ParsedReleaseMetadata? {
        return runCatching {
            val obj = JSONObject(rawJson)
            if (obj.optBoolean("draft", false)) return@runCatching null
            val tagName = obj.optString("tag_name", "").trim()
                .ifEmpty { obj.optString("name", "").trim() }
            val version = SemVer.parse(tagName) ?: return@runCatching null
            val releaseNotes = obj.optString("body", "").trim()
            val assets = obj.optJSONArray("assets") ?: return@runCatching null

            val exactApkName = expectedApkName(version)
            var apkName: String? = null
            var apkUrl: String? = null
            var apkSize = 0L
            var sumsUrl: String? = null

            for (i in 0 until assets.length()) {
                val asset = assets.optJSONObject(i) ?: continue
                val name = asset.optString("name", "").trim()
                if (name.isEmpty()) continue
                val resolvedUrl = resolveAssetDownloadUrl(asset, name, tagName, mirror) ?: continue
                when {
                    name.equals(SHA256_SUMS_NAME, ignoreCase = true) -> {
                        sumsUrl = resolvedUrl
                    }
                    name.equals(exactApkName, ignoreCase = true) -> {
                        apkName = name
                        apkUrl = resolvedUrl
                        apkSize = asset.optLong("size", 0L).coerceAtLeast(0L)
                    }
                    apkName == null &&
                        name.startsWith("Remote.rs-", ignoreCase = true) &&
                        name.endsWith("-android.apk", ignoreCase = true) -> {
                        apkName = name
                        apkUrl = resolvedUrl
                        apkSize = asset.optLong("size", 0L).coerceAtLeast(0L)
                    }
                }
            }

            if (apkName == null || apkUrl == null) return@runCatching null
            ParsedReleaseMetadata(
                version = version,
                tagName = tagName,
                releaseNotes = releaseNotes,
                apkFileName = apkName,
                apkDownloadUrl = apkUrl,
                apkSizeBytes = apkSize,
                sha256SumsUrl = sumsUrl,
                mirror = mirror
            )
        }.getOrNull()
    }

    fun parseSha256ForFile(sha256SumsText: String, targetFileName: String): String? {
        val wantedBase = targetFileName.trim().substringAfterLast('/')
        if (wantedBase.isEmpty()) return null
        for (rawLine in sha256SumsText.lineSequence()) {
            val line = rawLine.trim()
            if (line.isEmpty() || line.startsWith("#")) continue
            val firstWs = line.indexOfFirst { it.isWhitespace() }
            if (firstWs <= 0) continue
            val hash = line.substring(0, firstWs).trim()
            if (!SHA256_HEX_REGEX.matches(hash)) continue
            val rawPath = line.substring(firstWs).trim().removePrefix("*").trim()
            val candidateBase = rawPath.substringAfterLast('/').substringAfterLast('\\')
            if (candidateBase.equals(wantedBase, ignoreCase = true)) {
                return hash.lowercase()
            }
        }
        return null
    }

    internal fun resolveAssetDownloadUrl(
        asset: JSONObject,
        assetName: String,
        tagName: String,
        mirror: UpdateMirror
    ): String? {
        val candidates = listOf(
            asset.optString("browser_download_url", "").trim(),
            asset.optString("download_url", "").trim(),
            asset.optString("path", "").trim(),
            asset.optString("url", "").trim()
        )
        for (raw in candidates) {
            if (raw.isEmpty()) continue
            if (raw.startsWith("https://", ignoreCase = true) ||
                raw.startsWith("http://", ignoreCase = true)
            ) {
                return raw
            }
            if (raw.startsWith("/") && mirror == UpdateMirror.CNB) {
                return "$CNB_ORIGIN$raw"
            }
        }
        if (mirror == UpdateMirror.CNB && tagName.isNotBlank() && assetName.isNotBlank()) {
            return "$CNB_ORIGIN$CNB_REPO_PATH/-/releases/download/$tagName/$assetName"
        }
        return null
    }

    internal fun openConnectionWithRedirects(
        urlString: String,
        userAgentVersion: String,
        accept: String = "application/json"
    ): HttpURLConnection {
        var currentUrl = urlString
        var redirects = 0
        while (true) {
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                requestMethod = "GET"
                connectTimeout = CONNECT_TIMEOUT_MS
                readTimeout = READ_TIMEOUT_MS
                setRequestProperty("Accept", accept)
                setRequestProperty("User-Agent", "Remote.rs-Android/$userAgentVersion")
            }
            val code = conn.responseCode
            if (code in listOf(301, 302, 303, 307, 308)) {
                val location = conn.getHeaderField("Location")?.trim().orEmpty()
                conn.disconnect()
                if (location.isEmpty() || redirects >= MAX_REDIRECTS) {
                    error("Too many redirects (HTTP $code)")
                }
                val nextUrl = resolveRedirectUrl(currentUrl, location)
                    ?: error("Blocked unsafe redirect from $currentUrl")
                currentUrl = nextUrl
                redirects++
                continue
            }
            if (code !in 200..299) {
                conn.disconnect()
                error("HTTP $code")
            }
            return conn
        }
    }

    internal fun resolveRedirectUrl(currentUrl: String, location: String): String? {
        val trimmed = location.trim()
        if (trimmed.isEmpty()) return null
        val baseUri = runCatching { URI(currentUrl) }.getOrNull() ?: return null
        val resolved = runCatching {
            if (trimmed.startsWith("//")) {
                URI("${baseUri.scheme}:$trimmed")
            } else {
                baseUri.resolve(trimmed)
            }
        }.getOrNull() ?: return null
        val nextScheme = resolved.scheme?.lowercase().orEmpty()
        if (nextScheme != "https" && nextScheme != "http") return null
        if (baseUri.scheme.equals("https", ignoreCase = true) && nextScheme != "https") {
            return null
        }
        return resolved.toString()
    }

    private fun fetchText(urlString: String, userAgentVersion: String): Result<String> {
        return runCatching {
            val conn = openConnectionWithRedirects(urlString, userAgentVersion)
            try {
                BufferedInputStream(conn.inputStream).use { input ->
                    val out = ByteArrayOutputStream()
                    val buf = ByteArray(8192)
                    var total = 0
                    while (true) {
                        val read = input.read(buf)
                        if (read <= 0) break
                        total += read
                        if (total > MAX_TEXT_RESPONSE_BYTES) {
                            error("Response exceeds size limit.")
                        }
                        out.write(buf, 0, read)
                    }
                    out.toString(Charsets.UTF_8.name())
                }
            } finally {
                conn.disconnect()
            }
        }
    }
}
