package dev.eternai.app.engine

import java.io.File
import java.io.IOException
import java.security.MessageDigest

/**
 * Persistent cache for gateway images so history pictures remain available after
 * the process restarts or the phone goes offline.
 */
internal class ImageDiskCache(
    private val directory: File,
    private val maxBytes: Long = DEFAULT_MAX_BYTES,
) {
    fun read(path: String): ByteArray? {
        val file = fileFor(path) ?: return null
        if (!file.isFile) return null
        file.setLastModified(System.currentTimeMillis())
        return file.readBytes()
    }

    /**
     * Writes atomically and evicts least-recently-used entries past the size cap.
     * Returns false for invalid paths or an individual image larger than the cap.
     */
    fun write(path: String, bytes: ByteArray): Boolean {
        val file = fileFor(path) ?: return false
        if (bytes.size.toLong() > maxBytes) return false
        if (!directory.exists() && !directory.mkdirs()) {
            throw IOException("could not create image cache directory: $directory")
        }

        val temp = File(directory, "${file.name}.tmp")
        temp.writeBytes(bytes)
        if (file.exists() && !file.delete()) {
            temp.delete()
            throw IOException("could not replace cached image: $file")
        }
        if (!temp.renameTo(file)) {
            temp.delete()
            throw IOException("could not finalize cached image: $file")
        }
        file.setLastModified(System.currentTimeMillis())
        prune(keep = file)
        return true
    }

    private fun fileFor(path: String): File? {
        if (!ImageRefs.isReference(path)) return null
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(path.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it.toInt() and 0xff) }
        return File(directory, "$digest.img")
    }

    private fun prune(keep: File) {
        val entries = directory.listFiles()
            ?.filter { it.isFile && it.extension == "img" }
            ?: return
        var total = entries.sumOf { it.length() }
        for (oldest in entries.filterNot { it == keep }.sortedBy { it.lastModified() }) {
            if (total <= maxBytes) break
            val size = oldest.length()
            if (oldest.delete()) total -= size
        }
    }

    private companion object {
        const val DEFAULT_MAX_BYTES = 256L * 1024 * 1024
    }
}
