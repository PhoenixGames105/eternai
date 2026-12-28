package dev.eternai.app.viewmodel

import dev.eternai.app.sync.OutboxSync
import org.junit.Assert.assertEquals
import org.junit.Test

class HighPowerContextTest {

    @Test
    fun usesTheEngineWindowReportedByHealth() {
        assertEquals(262_144L, highPowerContext(262_144))
    }

    @Test
    fun fallsBackToTheEdgeBudgetBeforeTheFirstProbe() {
        // Guessing high would overrun a window the model cannot serve; guessing
        // the known-safe edge budget only costs memory.
        assertEquals(OutboxSync.DEFAULT_EDGE_CTX, highPowerContext(0))
        assertEquals(OutboxSync.DEFAULT_EDGE_CTX, highPowerContext(-1))
    }

    @Test
    fun neverAsksForLessThanTheEdgeBudgetCanHold() {
        // A desktop engine started with a tiny window must not shrink the prompt
        // below what the edge path already assumes, or disposeWindow rejects it.
        assertEquals(OutboxSync.DEFAULT_EDGE_CTX, highPowerContext(1_024))
    }

    @Test
    fun aStoredCapNarrowsTheWindow() {
        // The cap carries 20% headroom so injected blocks plus the next
        // exchange cannot push the window over the limit mid-message.
        assertEquals(52_428L, cappedHighPowerContext(262_144, 65_536))
    }

    @Test
    fun anUnsetCapFollowsTheEngineWindow() {
        assertEquals(262_144L, cappedHighPowerContext(262_144, 0))
    }
}
