package dev.eternai.app.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.json.JSONObject

class ImageGenerationSettingsTest {
    @Test
    fun `settings round trip the gateway json shape`() {
        val settings = ImageGenerationSettings(
            modelDecides = false,
            steps = 42,
            cfgScale = 6.5f,
            appendedText = "<lora:style:0.7>",
        )

        assertEquals(settings, ImageGenerationSettings.fromJson(settings.toJson()))
        assertFalse(settings.toJson().getBoolean("model_decides"))
        assertEquals(42, settings.toJson().getInt("steps"))
        assertEquals(6.5, settings.toJson().getDouble("cfg_scale"), 0.0001)
        assertEquals("<lora:style:0.7>", settings.toJson().getString("appended_text"))
    }

    @Test
    fun `missing and out of range values use safe defaults`() {
        val settings = ImageGenerationSettings.fromJson(JSONObject("""{"steps":999,"cfg_scale":-2}"""))

        assertTrue(settings.modelDecides)
        assertEquals(150, settings.steps)
        assertEquals(0f, settings.cfgScale)
        assertEquals("", settings.appendedText)
    }
}
