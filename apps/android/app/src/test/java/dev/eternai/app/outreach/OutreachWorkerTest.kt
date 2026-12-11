package dev.eternai.app.outreach

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Calendar

class OutreachWorkerTest {

    private fun at(hour: Int, minute: Int = 0): Long =
        Calendar.getInstance().apply {
            set(2026, Calendar.DECEMBER, 10, hour, minute, 0)
            set(Calendar.MILLISECOND, 0)
        }.timeInMillis

    @Test
    fun `due when no deadline is armed`() {
        assertTrue(OutreachWorker.isDue(0L, at(12)))
    }

    @Test
    fun `not due before the deadline`() {
        val now = at(12)
        assertFalse(OutreachWorker.isDue(now + 60_000, now))
    }

    @Test
    fun `due exactly at the deadline`() {
        val now = at(12)
        assertTrue(OutreachWorker.isDue(now, now))
    }

    @Test
    fun `quiet hours wrap midnight`() {
        assertTrue(OutreachWorker.isQuietHours(at(22), 22, 8))
        assertTrue(OutreachWorker.isQuietHours(at(23, 59), 22, 8))
        assertTrue(OutreachWorker.isQuietHours(at(0), 22, 8))
        assertTrue(OutreachWorker.isQuietHours(at(7, 59), 22, 8))
        assertFalse(OutreachWorker.isQuietHours(at(8), 22, 8))
        assertFalse(OutreachWorker.isQuietHours(at(12), 22, 8))
        assertFalse(OutreachWorker.isQuietHours(at(21, 59), 22, 8))
    }

    @Test
    fun `custom same-day quiet window`() {
        // A same-day window [start, end) covers whole quiet hours only.
        assertFalse(OutreachWorker.isQuietHours(at(8, 59), 9, 17))
        assertTrue(OutreachWorker.isQuietHours(at(9), 9, 17))
        assertTrue(OutreachWorker.isQuietHours(at(12), 9, 17))
        assertTrue(OutreachWorker.isQuietHours(at(16, 59), 9, 17))
        assertFalse(OutreachWorker.isQuietHours(at(17), 9, 17))
    }

    @Test
    fun `rolled deadline lands inside the min-gap window`() {
        val now = at(12)
        val gapMs = 2 * 60L * 60L * 1000L
        repeat(50) {
            val rolled = OutreachWorker.rollDeadline(now, minGapHours = 2, randomOffset = (Math.random() * gapMs).toLong())
            val delta = rolled - now
            assertTrue("rolled deadline $delta ms outside window", delta in gapMs..(2 * gapMs))
        }
    }

    @Test
    fun `rolled deadline boundary offsets`() {
        val now = at(12)
        val gapMs = 2 * 60L * 60L * 1000L
        assertEquals(now + gapMs, OutreachWorker.rollDeadline(now, minGapHours = 2, randomOffset = 0))
        assertEquals(
            now + 2 * gapMs - 1,
            OutreachWorker.rollDeadline(now, minGapHours = 2, randomOffset = gapMs - 1),
        )
    }
}