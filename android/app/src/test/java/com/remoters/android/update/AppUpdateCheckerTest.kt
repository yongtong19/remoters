package com.remoters.android.update

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class AppUpdateCheckerTest {

    @Test
    fun semVerParsesAndComparesIncludingPrereleaseAndPrefixes() {
        val v022 = SemVer.parse("v0.2.2")!!
        val v030Rc1 = SemVer.parse("v0.3.0-rc.1")!!
        val v030Rc2 = SemVer.parse("0.3.0-rc.2+build.42")!!
        val v030 = SemVer.parse("V0.3.0")!!
        val v100 = SemVer.parse("1.0")!!

        assertTrue(v022 < v030Rc1)
        assertTrue(v030Rc1 < v030Rc2)
        assertTrue(v030Rc2 < v030)
        assertTrue(v030 < v100)
        assertEquals(0, SemVer.parse("0.3.0")!!.compareTo(v030))
        assertEquals("0.3.0-rc.1", v030Rc1.toString())
        assertEquals("1.0.0", v100.toString())

        assertNull(SemVer.parse(""))
        assertNull(SemVer.parse("not-a-version"))
        assertNull(SemVer.parse("1.2.3.4"))
        assertNull(SemVer.parse("-1.0.0"))
    }

    @Test
    fun parsesSha256SumsFormatsAndRejectsInvalidDigests() {
        val validDigest = "a".repeat(64)
        val otherDigest = "b".repeat(64)
        val text = """
            # Release checksums
            $otherDigest  Remote.rs-0.3.0-macos-arm64.dmg
            $validDigest *dist/Remote.rs-0.3.0-android.apk
            short-hash  Remote.rs-0.3.0-windows.exe
        """.trimIndent()

        assertEquals(
            validDigest,
            AppUpdateChecker.parseSha256ForFile(text, "Remote.rs-0.3.0-android.apk")
        )
        assertEquals(
            otherDigest,
            AppUpdateChecker.parseSha256ForFile(text, "Remote.rs-0.3.0-macos-arm64.dmg")
        )
        assertNull(AppUpdateChecker.parseSha256ForFile(text, "Remote.rs-0.3.0-windows.exe"))
        assertNull(AppUpdateChecker.parseSha256ForFile(text, "missing.apk"))
    }

    @Test
    fun checksCnbPrimaryFirstAndResolvesRelativeAssetPaths() {
        val digest = "0123456789abcdef".repeat(4)
        val cnbJson = """
            {
              "tag_name": "v0.3.0",
              "body": "Added auto-update and file transfer.",
              "assets": [
                {
                  "name": "Remote.rs-0.3.0-android.apk",
                  "path": "/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-0.3.0-android.apk",
                  "size": 18500000
                },
                {
                  "name": "SHA256SUMS.txt",
                  "path": "/yongtong.me/remote.rs/-/releases/download/v0.3.0/SHA256SUMS.txt"
                }
              ]
            }
        """.trimIndent()
        val sums = "$digest  Remote.rs-0.3.0-android.apk\n"
        val requestedUrls = mutableListOf<String>()

        val result = AppUpdateChecker.checkForUpdate("0.2.2") { url ->
            requestedUrls.add(url)
            when (url) {
                AppUpdateChecker.CNB_LATEST_RELEASE_URL -> Result.success(cnbJson)
                "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/SHA256SUMS.txt" ->
                    Result.success(sums)
                else -> Result.failure(IllegalStateException("Unexpected URL: $url"))
            }
        }

        assertTrue(result is UpdateCheckResult.UpdateAvailable)
        val release = (result as UpdateCheckResult.UpdateAvailable).release
        assertEquals("0.3.0", release.version)
        assertEquals(UpdateMirror.CNB, release.mirror)
        assertEquals(
            "https://cnb.cool/yongtong.me/remote.rs/-/releases/download/v0.3.0/Remote.rs-0.3.0-android.apk",
            release.apkDownloadUrl
        )
        assertEquals(digest, release.sha256)
        assertEquals(18500000L, release.assetSizeBytes)
        assertFalse(requestedUrls.contains(AppUpdateChecker.GITHUB_LATEST_RELEASE_URL))
    }

    @Test
    fun fallsBackToGithubWhenCnbFailsAndDetectsUpToDate() {
        val digest = "fedcba9876543210".repeat(4)
        val githubJson = """
            {
              "tag_name": "v0.3.0",
              "body": "GitHub mirror release notes.",
              "assets": [
                {
                  "name": "Remote.rs-0.3.0-android.apk",
                  "browser_download_url": "https://github.com/yongtong19/remoters/releases/download/v0.3.0/Remote.rs-0.3.0-android.apk",
                  "size": 19000000
                },
                {
                  "name": "SHA256SUMS.txt",
                  "browser_download_url": "https://github.com/yongtong19/remoters/releases/download/v0.3.0/SHA256SUMS.txt"
                }
              ]
            }
        """.trimIndent()

        val fallback = AppUpdateChecker.checkForUpdate("0.2.2") { url ->
            when (url) {
                AppUpdateChecker.CNB_LATEST_RELEASE_URL -> Result.failure(RuntimeException("timeout"))
                AppUpdateChecker.GITHUB_LATEST_RELEASE_URL -> Result.success(githubJson)
                "https://github.com/yongtong19/remoters/releases/download/v0.3.0/SHA256SUMS.txt" ->
                    Result.success("$digest  Remote.rs-0.3.0-android.apk\n")
                else -> Result.failure(RuntimeException("unexpected $url"))
            }
        }

        assertTrue(fallback is UpdateCheckResult.UpdateAvailable)
        val release = (fallback as UpdateCheckResult.UpdateAvailable).release
        assertEquals(UpdateMirror.GITHUB, release.mirror)
        assertEquals(digest, release.sha256)

        val upToDate = AppUpdateChecker.checkForUpdate("0.3.0") { url ->
            when (url) {
                AppUpdateChecker.CNB_LATEST_RELEASE_URL -> Result.failure(RuntimeException("offline"))
                AppUpdateChecker.GITHUB_LATEST_RELEASE_URL -> Result.success(githubJson)
                else -> Result.failure(RuntimeException("unexpected $url"))
            }
        }
        assertTrue(upToDate is UpdateCheckResult.UpToDate)
    }

    @Test
    fun installerVerifiesFileSha256AndRejectsTamperedContent() {
        val temp = File.createTempFile("remoters-sha-test", ".apk")
        try {
            temp.writeText("synthetic-apk-payload-v0.3.0")
            val expected = AppUpdateInstaller.computeSha256Hex(temp)
            assertNotNull(expected)
            assertEquals(64, expected.length)
            assertTrue(AppUpdateInstaller.verifySha256(temp, expected))
            assertTrue(AppUpdateInstaller.verifySha256(temp, expected.uppercase()))
            assertFalse(AppUpdateInstaller.verifySha256(temp, "0".repeat(64)))
            assertFalse(AppUpdateInstaller.verifySha256(temp, "too-short"))
        } finally {
            temp.delete()
        }
    }

    @Test
    fun redirectResolutionSupportsSchemeRelativeAndBlocksHttpsDowngrade() {
        assertEquals(
            "https://cdn.example.invalid/pkg.apk",
            AppUpdateChecker.resolveRedirectUrl(
                "https://cnb.cool/yongtong.me/remote.rs/-/releases/latest",
                "//cdn.example.invalid/pkg.apk"
            )
        )
        assertNull(
            AppUpdateChecker.resolveRedirectUrl(
                "https://cnb.cool/yongtong.me/remote.rs/-/releases/latest",
                "http://insecure.example.invalid/pkg.apk"
            )
        )
    }
}
