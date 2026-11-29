package com.remoters.android.update

import android.content.Context
import android.content.Intent
import android.provider.Settings
import androidx.core.content.FileProvider
import androidx.core.net.toUri
import java.io.BufferedInputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.MessageDigest

object AppUpdateInstaller {
    private const val UPDATES_SUBDIR = "updates"
    private const val BUFFER_SIZE = 64 * 1024

    fun updatesDir(context: Context): File =
        File(context.cacheDir, UPDATES_SUBDIR).apply { mkdirs() }

    fun computeSha256Hex(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buf = ByteArray(BUFFER_SIZE)
        FileInputStream(file).use { input ->
            while (true) {
                val read = input.read(buf)
                if (read <= 0) break
                digest.update(buf, 0, read)
            }
        }
        return digest.digest().joinToString(separator = "") { b -> "%02x".format(b) }
    }

    fun verifySha256(file: File, expectedHex: String): Boolean {
        val normalizedExpected = expectedHex.trim().lowercase()
        if (normalizedExpected.length != 64 || !file.isFile || file.length() <= 0L) {
            return false
        }
        val actual = runCatching { computeSha256Hex(file) }.getOrNull() ?: return false
        return constantTimeEquals(actual, normalizedExpected)
    }

    fun downloadAndVerifyApk(
        context: Context,
        release: AppUpdateRelease,
        userAgentVersion: String,
        onProgress: (bytesRead: Long, totalBytes: Long) -> Unit,
        onVerifying: () -> Unit = {}
    ): Result<File> {
        val dir = updatesDir(context)
        val safeName = release.apkFileName
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .ifBlank { "Remote.rs-${release.version}-android.apk" }
        val finalFile = File(dir, safeName)
        if (finalFile.isFile && verifySha256(finalFile, release.sha256)) {
            val size = finalFile.length()
            onProgress(size, size)
            return Result.success(finalFile)
        }

        val partFile = File(dir, "$safeName.part")
        if (partFile.exists()) {
            partFile.delete()
        }

        return runCatching {
            val conn = AppUpdateChecker.openConnectionWithRedirects(
                urlString = release.apkDownloadUrl,
                userAgentVersion = userAgentVersion,
                accept = "application/vnd.android.package-archive, application/octet-stream, */*"
            )
            try {
                val contentLength = conn.contentLengthLong.takeIf { it > 0L }
                    ?: release.assetSizeBytes.takeIf { it > 0L }
                    ?: -1L
                var bytesRead = 0L
                var lastReported = 0L
                val buf = ByteArray(BUFFER_SIZE)
                onProgress(0L, contentLength)
                BufferedInputStream(conn.inputStream, BUFFER_SIZE).use { input ->
                    FileOutputStream(partFile).use { output ->
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            output.write(buf, 0, n)
                            bytesRead += n
                            if (bytesRead - lastReported >= BUFFER_SIZE ||
                                (contentLength > 0L && bytesRead >= contentLength)
                            ) {
                                lastReported = bytesRead
                                onProgress(bytesRead, contentLength)
                            }
                        }
                        output.flush()
                    }
                }
                onProgress(bytesRead, if (contentLength > 0L) contentLength else bytesRead)
            } finally {
                conn.disconnect()
            }

            onVerifying()
            if (!verifySha256(partFile, release.sha256)) {
                partFile.delete()
                error("SHA-256 checksum verification failed.")
            }

            if (finalFile.exists()) {
                finalFile.delete()
            }
            if (!partFile.renameTo(finalFile)) {
                partFile.copyTo(finalFile, overwrite = true)
                partFile.delete()
            }

            // Clean up older cached APKs
            dir.listFiles()?.forEach { existing ->
                if (existing.name != finalFile.name) {
                    runCatching { existing.delete() }
                }
            }
            finalFile
        }.onFailure {
            runCatching { partFile.delete() }
        }
    }

    fun canRequestPackageInstalls(context: Context): Boolean =
        context.packageManager.canRequestPackageInstalls()

    fun createUnknownSourcesSettingsIntent(context: Context): Intent =
        Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            "package:${context.packageName}".toUri()
        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    fun launchApkInstaller(context: Context, apkFile: File): Result<Unit> {
        return runCatching {
            val authority = "${context.packageName}.fileprovider"
            val uri = FileProvider.getUriForFile(context, authority, apkFile)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
        }
    }

    private fun constantTimeEquals(a: String, b: String): Boolean {
        if (a.length != b.length) return false
        var diff = 0
        for (i in a.indices) {
            diff = diff or (a[i].code xor b[i].code)
        }
        return diff == 0
    }
}
