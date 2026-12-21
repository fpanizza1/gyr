package app.gyr

import android.content.ContentValues
import android.content.Context
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.util.Log
import java.io.File

/**
 * Moves a file downloaded by the Rust side (`src/files.rs`) into the device's Downloads folder:
 * a worker thread waits in [nativeNextSave] for `(id, filename, mime, srcPath)` and writes the
 * bytes into [MediaStore.Downloads] (API 29+) or public Downloads (older Android), reporting the
 * saved display name or error back via [nativeSaveResult].
 */
object GyrFiles {
    private var started = false

    /** Starts the downloads worker thread, once per process (libgyr.so must be loaded). */
    @Synchronized
    fun start(ctx: Context) {
        if (started) return
        started = true
        val app = ctx.applicationContext
        Thread({
            while (true) {
                val payload = nativeNextSave() ?: continue
                val parts = payload.split('\n', limit = 4)
                if (parts.size != 4) continue
                val id = parts[0].toLongOrNull() ?: continue
                val filename = parts[1]
                val mime = parts[2]
                val srcPath = parts[3]
                try {
                    val saved = saveToDownloads(app, File(srcPath), filename, mime)
                    nativeSaveResult(id, true, saved)
                } catch (e: Exception) {
                    Log.w("Gyr", "download save failed: ${e.message}")
                    nativeSaveResult(id, false, e.message ?: "Couldn't save to Downloads")
                }
            }
        }, "gyr-files").apply { isDaemon = true }.start()
    }

    private fun saveToDownloads(ctx: Context, src: File, filename: String, mime: String): String {
        val safeMime = mime.ifBlank { "application/octet-stream" }
        if (Build.VERSION.SDK_INT >= 29) {
            val resolver = ctx.contentResolver
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, filename)
                put(MediaStore.Downloads.MIME_TYPE, safeMime)
                put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: throw IllegalStateException("MediaStore refused the download")
            try {
                resolver.openOutputStream(uri)?.use { out ->
                    src.inputStream().use { input -> input.copyTo(out) }
                } ?: throw IllegalStateException("Couldn't open output stream")
                val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
                resolver.update(uri, done, null, null)
                // MediaStore may deduplicate the display name (e.g. `report (1).pdf`).
                resolver.query(uri, arrayOf(MediaStore.Downloads.DISPLAY_NAME), null, null, null)?.use { c ->
                    if (c.moveToFirst()) {
                        val actual = c.getString(0)
                        if (!actual.isNullOrBlank()) return actual
                    }
                }
                return filename
            } catch (e: Exception) {
                try {
                    resolver.delete(uri, null, null)
                } catch (_: Exception) {
                }
                throw e
            }
        } else {
            @Suppress("DEPRECATION")
            val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
            if (!dir.exists()) dir.mkdirs()
            val dest = uniqueFile(dir, filename)
            src.inputStream().use { input ->
                dest.outputStream().use { out -> input.copyTo(out) }
            }
            return dest.name
        }
    }

    private fun uniqueFile(dir: File, filename: String): File {
        val first = File(dir, filename)
        if (!first.exists()) return first
        val dot = filename.lastIndexOf('.')
        val stem = if (dot > 0) filename.substring(0, dot) else filename
        val ext = if (dot > 0) filename.substring(dot) else ""
        for (n in 1..9999) {
            val candidate = File(dir, "$stem ($n)$ext")
            if (!candidate.exists()) return candidate
        }
        return File(dir, "$stem-${System.currentTimeMillis()}$ext")
    }

    /** Blocks until there is a downloaded file to save; returns `"id\nfilename\nmime\nsrcPath"`. */
    @JvmStatic
    external fun nativeNextSave(): String?

    /** Reports whether saving job [id] succeeded ([detail] is the saved filename or error message). */
    @JvmStatic
    external fun nativeSaveResult(id: Long, ok: Boolean, detail: String)
}
