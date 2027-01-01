package dev.eternai.app.engine

import dev.eternai.core.MessageDto
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * The phone must build the same `chat_template_kwargs` the desktop shell builds,
 * or the same switch would mean two different things depending on which device
 * sent the prompt.
 */
class RemoteThinkingTest {

    @Test
    fun `engine default sends nothing`() {
        assertNull(thinkingKwargs("", ""))
    }

    @Test
    fun `off closes the thinking block and drops the effort`() {
        assertEquals(
            JSONObject().put("enable_thinking", false).toString(),
            thinkingKwargs("off", "low").toString(),
        )
    }

    @Test
    fun `on carries the effort label`() {
        assertEquals(
            JSONObject().put("enable_thinking", true).put("reasoning_effort", "medium").toString(),
            thinkingKwargs("on", "medium").toString(),
        )
    }

    @Test
    fun `effort alone is sent without forcing thinking on`() {
        assertEquals(
            JSONObject().put("reasoning_effort", "xhigh").toString(),
            thinkingKwargs("", "xhigh").toString(),
        )
    }

    @Test
    fun `an unknown effort is ignored rather than sent`() {
        assertEquals(
            JSONObject().put("enable_thinking", true).toString(),
            thinkingKwargs("on", "ultra").toString(),
        )
        assertNull(thinkingKwargs("", "ultra"))
    }

    @Test
    fun `effort is normalised for case and padding`() {
        assertEquals(
            JSONObject().put("reasoning_effort", "low").toString(),
            thinkingKwargs("", "  LOW ").toString(),
        )
    }

    @Test
    fun `steering merges into the leading system message`() {
        val messages = listOf(
            MessageDto("system", "You are warm.", null, null, null, null),
            MessageDto("user", "hi", null, null, null, null),
        )
        val steered = steerForThinking(messages)
        assertEquals(2, steered.size)
        assertEquals("system", steered[0].role)
        assertEquals("You are warm.\n\n$THINKING_STEERING", steered[0].content)
        // The original list is untouched.
        assertEquals("You are warm.", messages[0].content)
    }

    @Test
    fun `steering inserts a system message when the history has none`() {
        val messages = listOf(MessageDto("user", "hi", null, null, null, null))
        val steered = steerForThinking(messages)
        assertEquals(2, steered.size)
        assertEquals("system", steered[0].role)
        assertEquals(THINKING_STEERING, steered[0].content)
    }
}
