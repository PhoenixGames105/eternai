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
    fun `quiet hours span 22 through 8`() {
        assertTrue(OutreachWorker.isQuietHours(at(22)))
        assertTrue(OutreachWorker.isQuietHours(at(23, 59)))
        assertTrue(OutreachWorker.isQuietHours(at(0)))
        assertTrue(OutreachWorker.isQuietHours(at(7, 59)))
        assertFalse(OutreachWorker.isQuietHours(at(8)))
        assertFalse(OutreachWorker.isQuietHours(at(12)))
        assertFalse(OutreachWorker.isQuietHours(at(21, 59)))
    }

    @Test
    fun `rolled deadline lands inside the 2-4 hour window`() {
        val now = at(12)
        repeat(50) {
            val rolled = OutreachWorker.rollDeadline(now, randomOffset = (Math.random() * 120L * 60 * 1000).toLong())
            val delta = rolled - now
            assertTrue("rolled deadline $delta ms outside window", delta in (120L * 60 * 1000)..(240L * 60 * 1000))
        }
    }

    @Test
    fun `rolled deadline boundary offsets`() {
        val now = at(12)
        assertEquals(now + 120L * 60 * 1000, OutreachWorker.rollDeadline(now, 0))
        assertEquals(
            now + 240L * 60 * 1000 - 1,
            OutreachWorker.rollDeadline(now, 120L * 60 * 1000 - 1),
        )
    }
}