package dev.eternai.app.data

import org.json.JSONObject

data class ImageGenerationSettings(
    val modelDecides: Boolean = true,
    val steps: Int = 20,
    val cfgScale: Float = 7f,
    val appendedText: String = "",
    val sampler: String = "",
    val scheduler: String = "",
) {
    fun toJson(): JSONObject = JSONObject()
        .put("model_decides", modelDecides)
        .put("steps", steps)
        .put("cfg_scale", cfgScale.toDouble())
        .put("appended_text", appendedText)
        .put("sampler", sampler)
        .put("scheduler", scheduler)

    companion object {
        fun fromJson(json: JSONObject): ImageGenerationSettings = ImageGenerationSettings(
            modelDecides = json.optBoolean("model_decides", true),
            steps = json.optInt("steps", 20).coerceIn(1, 150),
            cfgScale = json.optDouble("cfg_scale", 7.0).toFloat().coerceIn(0f, 30f),
            appendedText = json.optString("appended_text").take(2000),
            sampler = json.optString("sampler").take(64),
            scheduler = json.optString("scheduler").take(64),
        )
    }
}
