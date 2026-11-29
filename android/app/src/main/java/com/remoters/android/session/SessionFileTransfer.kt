package com.remoters.android.session

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream

data class OutboundFileEntry(
    val name: String,
    val path: String
)

data class ReceivedFileItem(
    val relativePath: String,
    val savedPath: String,
    val bytes: Long
)

data class ReceivedFileBatchPayload(
    val batchId: Long,
    val stagingDir: String,
    val totalBytes: Long,
    val files: List<ReceivedFileItem>
)

data class FileTransferProgressState(
    val transferId: Long,
    val fileIndex: Int,
    val fileCount: Int,
    val currentFileName: String,
    val bytesSent: Long,
    val bytesTotal: Long
) {
    val progressFraction: Float
        get() = when {
            bytesTotal > 0L -> (bytesSent.toFloat() / bytesTotal.toFloat()).coerceIn(0f, 1f)
            fileCount > 0 -> ((fileIndex + 1).toFloat() / fileCount.toFloat()).coerceIn(0f, 1f)
            else -> 0f
        }
}

data class FileTransferEventNotice(
    val id: Long,
    val isReceived: Boolean,
    val fileCount: Int,
    val totalBytes: Long,
    val error: String? = null
)

object SessionFileTransfer {
    private const val INCOMING_DIR_NAME = "incoming_files"
    private const val OUTBOUND_DIR_NAME = "outbound_files"
    private const val DOWNLOADS_SUBFOLDER = "Remote.rs"
    private const val COPY_BUFFER_BYTES = 64 * 1024

    fun incomingStagingDir(context: Context): File =
        File(context.cacheDir, INCOMING_DIR_NAME).apply { mkdirs() }

    fun encodeOutboundEntriesJson(entries: List<OutboundFileEntry>): String {
        val arr = JSONArray()
        for (entry in entries) {
            arr.put(
                JSONObject()
                    .put("name", entry.name)
                    .put("path", entry.path)
            )
        }
        return arr.toString()
    }

    fun parseReceivedBatchJson(raw: String): ReceivedFileBatchPayload? {
        return runCatching {
            val obj = JSONObject(raw)
            val filesArr = obj.optJSONArray("files") ?: return@runCatching null
            val files = buildList(filesArr.length()) {
                for (i in 0 until filesArr.length()) {
                    val item = filesArr.optJSONObject(i) ?: continue
                    val rel = item.optString("relativePath", "").trim()
                    val saved = item.optString("savedPath", "").trim()
                    val bytes = item.optLong("bytes", 0L).coerceAtLeast(0L)
                    if (rel.isNotEmpty() && saved.isNotEmpty()) {
                        add(ReceivedFileItem(rel, saved, bytes))
                    }
                }
            }
            if (files.isEmpty()) return@runCatching null
            ReceivedFileBatchPayload(
                batchId = obj.optLong("batchId", 0L),
                stagingDir = obj.optString("stagingDir", "").trim(),
                totalBytes = obj.optLong("totalBytes", files.sumOf { it.bytes }),
                files = files
            )
        }.getOrNull()
    }

    fun sanitizeFileName(rawName: String?, fallbackIndex: Int = 1): String {
        val base = rawName
            ?.trim()
            ?.substringAfterLast('/')
            ?.substringAfterLast('\\')
            ?.replace('\u0000', '_')
            ?.replace(Regex("""[<>:"|?*]"""), "_")
            ?.trim('.', ' ')
            .orEmpty()
        return if (base.isEmpty() || base == "." || base == "..") {
            "file_$fallbackIndex"
        } else {
            base.take(180)
        }
    }

    fun deduplicateName(name: String, existing: MutableSet<String>): String {
        if (existing.add(name)) return name
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var suffix = 2
        while (true) {
            val candidate = "$stem ($suffix)$ext"
            if (existing.add(candidate)) return candidate
            suffix++
        }
    }

    fun stageOutboundUris(
        context: Context,
        transferId: Long,
        uris: List<Uri>
    ): Result<List<OutboundFileEntry>> {
        if (uris.isEmpty()) return Result.failure(IllegalArgumentException("No files selected."))
        val stageDir = File(File(context.cacheDir, OUTBOUND_DIR_NAME), transferId.toString())
        if (!stageDir.exists() && !stageDir.mkdirs()) {
            return Result.failure(IllegalStateException("Failed to create staging directory."))
        }
        return runCatching {
            val resolver = context.contentResolver
            val usedNames = mutableSetOf<String>()
            val entries = mutableListOf<OutboundFileEntry>()
            val buffer = ByteArray(COPY_BUFFER_BYTES)

            uris.forEachIndexed { idx, uri ->
                val rawName = resolveDisplayName(context, uri)
                val safeName = deduplicateName(sanitizeFileName(rawName, idx + 1), usedNames)
                val destFile = File(stageDir, safeName)
                resolver.openInputStream(uri)?.use { input ->
                    FileOutputStream(destFile).use { output ->
                        while (true) {
                            val read = input.read(buffer)
                            if (read <= 0) break
                            output.write(buffer, 0, read)
                        }
                        output.flush()
                    }
                } ?: error("Unable to open selected file: $safeName")
                entries.add(OutboundFileEntry(name = safeName, path = destFile.absolutePath))
            }
            entries
        }.onFailure {
            stageDir.deleteRecursively()
        }
    }

    fun cleanupOutboundStaging(context: Context, transferId: Long) {
        val stageDir = File(File(context.cacheDir, OUTBOUND_DIR_NAME), transferId.toString())
        runCatching { stageDir.deleteRecursively() }
    }

    fun exportReceivedBatchToDownloads(
        context: Context,
        batch: ReceivedFileBatchPayload
    ): Result<Int> {
        return runCatching {
            var exportedCount = 0
            val buffer = ByteArray(COPY_BUFFER_BYTES)
            for ((index, item) in batch.files.withIndex()) {
                val src = File(item.savedPath)
                if (!src.isFile) continue
                val displayName = sanitizeFileName(item.relativePath, index + 1)
                val mimeType = guessMimeType(displayName)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    val values = ContentValues().apply {
                        put(MediaStore.Downloads.DISPLAY_NAME, displayName)
                        put(MediaStore.Downloads.MIME_TYPE, mimeType)
                        put(
                            MediaStore.Downloads.RELATIVE_PATH,
                            "${Environment.DIRECTORY_DOWNLOADS}/$DOWNLOADS_SUBFOLDER"
                        )
                        put(MediaStore.Downloads.IS_PENDING, 1)
                    }
                    val resolver = context.contentResolver
                    val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                        ?: error("Failed to create download entry for $displayName")
                    try {
                        resolver.openOutputStream(uri)?.use { out ->
                            FileInputStream(src).use { input ->
                                while (true) {
                                    val read = input.read(buffer)
                                    if (read <= 0) break
                                    out.write(buffer, 0, read)
                                }
                                out.flush()
                            }
                        } ?: error("Failed to open output stream for $displayName")
                        val doneValues = ContentValues().apply {
                            put(MediaStore.Downloads.IS_PENDING, 0)
                        }
                        resolver.update(uri, doneValues, null, null)
                        exportedCount++
                    } catch (err: Throwable) {
                        resolver.delete(uri, null, null)
                        throw err
                    }
                } else {
                    val baseDir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
                        ?: File(context.filesDir, "Downloads")
                    val targetDir = File(baseDir, DOWNLOADS_SUBFOLDER).apply { mkdirs() }
                    val targetFile = uniqueTargetFile(targetDir, displayName)
                    FileInputStream(src).use { input ->
                        FileOutputStream(targetFile).use { out ->
                            while (true) {
                                val read = input.read(buffer)
                                if (read <= 0) break
                                out.write(buffer, 0, read)
                            }
                            out.flush()
                        }
                    }
                    exportedCount++
                }
            }
            cleanupReceivedStaging(context, batch)
            exportedCount
        }
    }

    private fun cleanupReceivedStaging(context: Context, batch: ReceivedFileBatchPayload) {
        val incomingRoot = incomingStagingDir(context).canonicalFile
        if (batch.stagingDir.isNotBlank()) {
            val dir = runCatching { File(batch.stagingDir).canonicalFile }.getOrNull()
            if (dir != null && dir.path.startsWith(incomingRoot.path + File.separator)) {
                runCatching { dir.deleteRecursively() }
                return
            }
        }
        batch.files.forEach { item ->
            val file = runCatching { File(item.savedPath).canonicalFile }.getOrNull()
            if (file != null && file.path.startsWith(incomingRoot.path + File.separator)) {
                runCatching { file.delete() }
            }
        }
    }

    private fun uniqueTargetFile(dir: File, name: String): File {
        var candidate = File(dir, name)
        if (!candidate.exists()) return candidate
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var suffix = 2
        while (candidate.exists()) {
            candidate = File(dir, "$stem ($suffix)$ext")
            suffix++
        }
        return candidate
    }

    private fun resolveDisplayName(context: Context, uri: Uri): String? {
        runCatching {
            context.contentResolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME),
                null,
                null,
                null
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (col >= 0) {
                        return cursor.getString(col)
                    }
                }
            }
        }
        return uri.lastPathSegment
    }

    private fun guessMimeType(fileName: String): String {
        val ext = fileName.substringAfterLast('.', "").lowercase()
        if (ext.isEmpty()) return "application/octet-stream"
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
            ?: "application/octet-stream"
    }
}
