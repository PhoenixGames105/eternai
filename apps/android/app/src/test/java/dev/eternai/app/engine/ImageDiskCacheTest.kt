package dev.eternai.app.engine

import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ImageDiskCacheTest {
    @get:Rule
    val temporaryFolder = TemporaryFolder()

    @Test
    fun `image survives cache recreation`() {
        val directory = File(temporaryFolder.root, "image-cache")
        val path = "images/20261203-090000-cat.png"
        val bytes = byteArrayOf(1, 2, 3, 4)

        assertTrue(ImageDiskCache(directory).write(path, bytes))

        assertArrayEquals(bytes, ImageDiskCache(directory).read(path))
    }

    @Test
    fun `invalid paths are never cached`() {
        val cache = ImageDiskCache(File(temporaryFolder.root, "image-cache"))

        assertFalse(cache.write("images/../secret.png", byteArrayOf(1)))
        assertNull(cache.read("images/../secret.png"))
    }

    @Test
    fun `least recently used image is evicted past the size limit`() {
        val directory = File(temporaryFolder.root, "image-cache")
        val cache = ImageDiskCache(directory, maxBytes = 3)
        val oldPath = "images/old.png"
        val newPath = "images/new.png"

        assertTrue(cache.write(oldPath, byteArrayOf(1, 2)))
        assertTrue(cache.write(newPath, byteArrayOf(3, 4)))

        assertNull(cache.read(oldPath))
        assertArrayEquals(byteArrayOf(3, 4), cache.read(newPath))
    }
}
