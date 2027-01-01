package dev.eternai.app.engine

import android.util.Log
import dev.eternai.app.EternApplication
import dev.eternai.app.data.RemoteThinking
import dev.eternai.app.net.GatewayException
import dev.eternai.app.tools.ToolCallAccumulator
import dev.eternai.app.util.optStringOrNull
import dev.eternai.core.MessageDto
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import kotlin.coroutines.coroutineContext

/**
 * Streams from the desktop's high-power model through the gateway.
 *
 * The request body is assembled here rather than in Rust: it is a plain OpenAI-shaped
 * object, and the gateway already owns the context budget for the 200k model — the phone
 * only sends the messages it was given.
 */
class GatewayEngine(private val app: EternApplication) : Engine {

    override val name: String = "high_power"
    override val model: String
        get() = app.probe.state.value.health?.model.orEmpty()

    override suspend fun generate(
        messages: List<MessageDto>,
        tools: JSONArray?,
        onChunk: (Chunk) -> Unit,
    ): Reply = withContext(Dispatchers.IO) {
        val device = app.prefs.device
            ?: return@withContext Reply("", Finish.Error, name, "", "not paired")

        val body = JSONObject()
            .put("model", model.ifEmpty { "etern" })
            .put("stream", true)
            .put("messages", toWire(messages))
        tools?.let { body.put("tools", it) }
        thinkingKwargs(app.prefs.remoteThinking, app.prefs.remoteReasoningEffort)
            ?.let { body.put("chat_template_kwargs", it) }

        val text = StringBuilder()
        val calls = ToolCallAccumulator()
        try {
            app.gateway.chatStream(device, body.toString()) { payload ->
                val choice = JSONObject(payload).optJSONArray("choices")?.optJSONObject(0)
                val delta = choice?.optJSONObject("delta") ?: return@chatStream
                delta.optStringOrNull("content")?.takeIf { it.isNotEmpty() }?.let {
                    text.append(it)
                    onChunk(Chunk(it))
                }
                delta.optStringOrNull("reasoning_content")?.takeIf { it.isNotEmpty() }
                    ?.let { onChunk(Chunk(it, thinking = true)) }
                calls.absorb(delta)
            }
            coroutineContext.ensureActive()
            Reply(text.toString(), Finish.Stop, name, model, toolCalls = calls.result())
        } catch (e: GatewayException) {
            Log.w(TAG, "gateway chat failed: ${e.message}")
            Reply(text.toString(), Finish.Error, name, model, "gateway ${e.status}: ${e.message}")
        } catch (e: java.io.IOException) {
            // Hanging the call up in cancel() surfaces here too, worded
            // differently per HTTP protocol version, so trust the latch.
            if (app.gateway.cancelledByUser) {
                Reply(text.toString(), Finish.Cancelled, name, model)
            } else {
                Log.w(TAG, "gateway stream broke: ${e.message}")
                Reply(text.toString(), Finish.Error, name, model, "network: ${e.message}")
            }
        } catch (e: org.json.JSONException) {
            Log.w(TAG, "gateway sent a non-JSON chunk: ${e.message}")
            Reply(text.toString(), Finish.Error, name, model, "malformed stream: ${e.message}")
        }
    }

    /**
     * Drops the gateway stream. The gateway's own decode continues to
     * completion, but nothing more reaches the phone and the turn ends here.
     */
    override fun cancel() {
        app.gateway.cancelActive()
    }

    private fun toWire(messages: List<MessageDto>): JSONArray =
        // Resolved at most once per path: the tool loop rebuilds the request every
        // round, and a remembered miss must not be re-fetched. Stored names carry a
        // timestamp, so a path that resolved stays valid and a miss stays a miss —
        // the cache never has to be invalidated, only kept small.
        wireMessages(messages, app.probe.state.value.health?.supportsVision == true) { path ->
            if (images.containsKey(path)) {
                images[path]
            } else {
                val device = app.prefs.device ?: return@wireMessages null
                app.gateway.fetchImage(device, path).also { found ->
                    if (images.size >= IMAGE_CACHE_MAX) images.clear()
                    images[path] = found
                }
            }
        }

    private val images = HashMap<String, String?>()

    private companion object {
        const val TAG = "EternGatewayEngine"

        /** Enough for a long tool loop; beyond it, start over rather than grow. */
        const val IMAGE_CACHE_MAX = 32
    }
}

/**
 * Builds the engine's `messages` array, mirroring `wire_messages()` in the
 * desktop shell so both tiers send the same thing.
 *
 * Text-only messages are handed over untouched. When the engine can see
 * pictures, the newest [ImageRefs.MAX_IMAGES_IN_REQUEST] references become
 * multimodal `content` arrays; everything older is reduced to prose, which is
 * exactly what the edge model sees. A reference whose bytes cannot be fetched is
 * likewise left as text — a picture deleted since must not fail the turn.
 */
internal fun wireMessages(
    messages: List<MessageDto>,
    vision: Boolean,
    dataUrl: (String) -> String?,
): JSONArray {
    val arr = JSONArray()
    for (m in messages) {
        val o = JSONObject().put("role", m.role).put("content", m.content)
        m.name?.let { o.put("name", it) }
        // Tool fields stay raw JSON strings so they replay byte-for-byte.
        m.toolCalls?.let { o.put("tool_calls", JSONArray(it)) }
        m.toolCallId?.let { o.put("tool_call_id", it) }
        arr.put(o)
    }
    if (!vision) return arr

    val stale = ImageRefs.staleRefs(
        (0 until arr.length()).map { arr.getJSONObject(it).getString("content") },
        ImageRefs.MAX_IMAGES_IN_REQUEST,
    )
    for (i in 0 until arr.length()) {
        val o = arr.getJSONObject(i)
        val content = o.getString("content")
        if (ImageRefs.refs(content).isEmpty()) continue
        val prose = ImageRefs.removeRefs(content, stale)
        val expanded = ImageRefs.expand(prose, dataUrl)
        // Unresolvable references collapse to prose; the turn must still go through.
        o.put("content", expanded ?: ImageRefs.strip(prose))
    }
    return arr
}

/**
 * Builds the `chat_template_kwargs` block for one remote turn, mirroring
 * `thinking_kwargs()` in the desktop shell so both sides behave identically.
 *
 * Returns null when the user left both switches alone: an explicit
 * `enable_thinking` would override a server launched with thinking forced on, so
 * "engine default" has to send nothing rather than a default of its own.
 * `enable_thinking: false` wins over the effort label, since a template that is
 * not thinking has no effort to spend.
 */
internal fun thinkingKwargs(thinking: String, effort: String): JSONObject? {
    val label = effort.trim().lowercase().takeIf { it in RemoteThinking.EFFORTS && it.isNotEmpty() }
    return when (thinking) {
        "off" -> JSONObject().put("enable_thinking", false)
        "on" -> JSONObject().put("enable_thinking", true)
            .also { if (label != null) it.put("reasoning_effort", label) }
        else -> if (label != null) JSONObject().put("reasoning_effort", label) else null
    }
}

