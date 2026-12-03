package dev.eternai.app.viewmodel

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The downsampling factor used before a picture is decoded. A phone camera
 * produces 12 MP images, which decode to ~48 MB of ARGB; a transcript of them
 * would end the process. Decoding at a power-of-two fraction is the cheap fix,
 * and the only part of the decode path that is pure.
 */
class ImageDecodeTest {
    @Test
    fun full_size_when_the_image_already_fits() {
        assertEquals(1, sampleSize(1000, 800, 1080))
        assertEquals(2, sampleSize(1080, 4000, 1080))
    }

    @Test
    fun halves_until_the_longest_edge_fits() {
        assertEquals(2, sampleSize(4000, 3000, 1080))
        assertEquals(4, sampleSize(8192, 1024, 1080))
        assertEquals(8, sampleSize(9000, 9000, 1080))
    }

    @Test
    fun never_returns_less_than_one() {
        assertEquals(1, sampleSize(0, 0, 1080))
    }
}
