package dev.eternai.app.net

import dev.eternai.app.data.Prefs
import dev.eternai.app.engine.ImageRefs
import dev.eternai.core.DeviceIdentity
import java.util.concurrent.TimeUnit
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager

/** A gateway call failed in a way the caller should surface or retry. */
class GatewayException(
    val status: Int = 0,
    override val message: String,
    cause: Throwable? = null,
) : RuntimeException(message, cause)

/**
 * HTTP client for the desktop gateway.
 *
 * Every request is HTTPS with the pinned cert, so a single client instance per
 * pin is enough. Rebuilding it on re-pair is intentional: the pin is baked into
 * the trust manager, not chosen per call, which removes the "forgot to pin"
 * failure mode entirely.
 */
class GatewayClient(private val prefs: Prefs) {

    @Volatile
    private var cached: Pair<String, OkHttpClient>? = null

    /**
     * Streaming variant. A big prompt is prefilled before the first token
     * arrives, and at 200k context that gap can outlast the ordinary read
     * timeout — which would look exactly like a dead network. Connect stays
     * short so an unreachable gateway still fails fast.
     */
    @Volatile
    private var cachedStream: Pair<String, OkHttpClient>? = null

    private val json = "application/json; charset=utf-8".toMediaType()

    private fun pinnedClient(pin: String, readTimeoutSeconds: Long): OkHttpClient {
        val trust = PinnedTrustManager(pin)
        val sslContext = SSLContext.getInstance("TLS").apply {
            init(null, arrayOf<X509TrustManager>(trust), null)
        }
        return OkHttpClient.Builder()
            .sslSocketFactory(sslContext.socketFactory, trust)
            .hostnameVerifier(PinningHostnameVerifier)
            .connectTimeout(4, TimeUnit.SECONDS)
            .readTimeout(readTimeoutSeconds, TimeUnit.SECONDS)
            .writeTimeout(30, TimeUnit.SECONDS)
            // A dead gateway should fail fast; the probe drives failover.
            .retryOnConnectionFailure(false)
            .build()
    }

    private fun pinned(pin: String): Pair<String, OkHttpClient> {
        cached?.let { if (it.first == pin) return it }
        val built = pinnedClient(pin, READ_TIMEOUT_SECONDS)
        cached = pin to built
        return cached!!
    }

    private fun client(): Pair<String, OkHttpClient> {
        val pin = prefs.certPin?.takeIf { it.isNotBlank() }
            ?: throw GatewayException(message = "not paired: no certificate pin")
        return pinned(pin)
    }

    private fun streamClient(): Pair<String, OkHttpClient> {
        val pin = prefs.certPin?.takeIf { it.isNotBlank() }
            ?: throw GatewayException(message = "not paired: no certificate pin")
        cachedStream?.let { if (it.first == pin) return it }
        val built = pinnedClient(pin, STREAM_READ_TIMEOUT_SECONDS)
        cachedStream = pin to built
        return cachedStream!!
    }

    private fun baseUrl(): String {
        val host = prefs.host?.takeIf { it.isNotBlank() }
            ?: throw GatewayException(message = "not paired: no gateway host")
        return "https://$host:${prefs.port}"
    }

    /** Drops the cached client so a new pin takes effect immediately. */
    fun invalidate() {
        cached = null
        cachedStream = null
    }

    /**
     * `GET /health`. Pairing uses this before any credential exists, hence the
     * explicit target instead of prefs.
     */
    fun health(host: String, port: Long, pin: String): String {
        val trust = PinnedTrustManager(pin)
        val sslContext = SSLContext.getInstance("TLS").apply {
            init(null, arrayOf<X509TrustManager>(trust), null)
        }
        val bootstrap = OkHttpClient.Builder()
            .sslSocketFactory(sslContext.socketFactory, trust)
            .hostnameVerifier(PinningHostnameVerifier)
            .connectTimeout(3, TimeUnit.SECONDS)
            .readTimeout(5, TimeUnit.SECONDS)
            .retryOnConnectionFailure(false)
            .build()
        return execute(bootstrap, Request.Builder().url("https://$host:$port/health").build())
    }

    /** Liveness check for the probe: cheap, and must not need a device token. */
    fun probe(): String {
        val (pin, c) = client()
        val body = execute(c, Request.Builder().url("${baseUrl()}/health").build())
        // A cert swap mid-session must not keep working on a stale pin.
        if (prefs.certPin != pin) invalidate()
        return body
    }

    /** Unauthenticated: the pair code is the credential. */
    fun pair(target: dev.eternai.core.PairTarget, bodyJson: String): String {
        val trust = PinnedTrustManager(target.certPin)
        val sslContext = SSLContext.getInstance("TLS").apply {
            init(null, arrayOf<X509TrustManager>(trust), null)
        }
        val bootstrap = OkHttpClient.Builder()
            .sslSocketFactory(sslContext.socketFactory, trust)
            .hostnameVerifier(PinningHostnameVerifier)
            .connectTimeout(5, TimeUnit.SECONDS)
            .readTimeout(15, TimeUnit.SECONDS)
            .retryOnConnectionFailure(false)
            .build()
        return execute(
            bootstrap,
            Request.Builder()
                .url("https://${target.host}:${target.port}/etern/pair")
                .post(bodyJson.toRequestBody(json))
                .build(),
        )
    }

    fun get(pathWithQuery: String, device: DeviceIdentity): String {
        val (_, c) = client()
        return execute(
            c,
            Request.Builder()
                .url(baseUrl() + pathWithQuery)
                .header("authorization", "Bearer ${device.token}")
                .build(),
        )
    }

    fun post(path: String, device: DeviceIdentity, bodyJson: String): String {
        val (_, c) = client()
        return execute(
            c,
            Request.Builder()
                .url(baseUrl() + path)
                .header("authorization", "Bearer ${device.token}")
                .post(bodyJson.toRequestBody(json))
                .build(),
        )
    }

    fun put(path: String, device: DeviceIdentity, bodyJson: String): String {
        val (_, c) = client()
        return execute(
            c,
            Request.Builder()
                .url(baseUrl() + path)
                .header("authorization", "Bearer ${device.token}")
                .put(bodyJson.toRequestBody(json))
                .build(),
        )
    }

    fun getImageSettings(device: DeviceIdentity): String =
        get("/etern/image-settings", device)

    fun putImageSettings(device: DeviceIdentity, bodyJson: String): String =
        put("/etern/image-settings", device, bodyJson)

    // -- companions -------------------------------------------------------------

    /**
     * Registers or renames a companion on the desktop, so creations made
     * offline on the phone eventually appear in the desktop's selector.
     * Returns true when the desktop accepted the companion. Throws
     * [GatewayException] when unreachable — callers treat that as "retry
     * later", the companion row also appears via the first synced turn.
     */
    fun upsertCompanion(id: String, name: String, personality: String): Boolean {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        val body = JSONObject()
            .put("id", id)
            .put("name", name)
            .put("personality", personality.ifBlank { JSONObject.NULL })
            .toString()
        try {
            post("/etern/companions", device, body)
            return true
        } catch (e: GatewayException) {
            if (e.message?.contains("already exists") == true) {
                put("/etern/companions/$id", device, JSONObject().put("name", name).toString())
                return true
            }
            throw e
        }
    }

    /**
     * Removes a companion from the desktop, mirroring a local deletion.
     * Deleting something the gateway never heard of is not an error — the
     * end state the caller wants is simply already true.
     */
    fun deleteCompanion(id: String): Boolean {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        val (_, c) = client()
        try {
            execute(
                c,
                Request.Builder()
                    .url(baseUrl() + "/etern/companions/" + java.net.URLEncoder.encode(id, "UTF-8"))
                    .header("authorization", "Bearer ${device.token}")
                    .delete()
                    .build(),
            )
            return true
        } catch (e: GatewayException) {
            if (e.message?.contains("not found") == true) return true
            throw e
        }
    }

    /** The companion list as stored on the gateway, for pull-based sync. */
    fun listCompanions(): String {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        return get("/etern/companions", device)
    }

    /**
     * Asks the gateway to duplicate a companion: personality (from its meta
     * slot), and optionally its transcript and memory. Used by the phone's
     * duplicate flow so a phone-created copy carries the source's history to
     * the desktop the way a desktop duplicate does.
     */
    fun duplicateCompanion(
        sourceId: String,
        newId: String,
        newName: String,
        copyMemory: Boolean,
        copyChat: Boolean,
    ): Boolean {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        val body = JSONObject()
            .put("new_id", newId)
            .put("new_name", newName)
            .put("copy_memory", copyMemory)
            .put("copy_chat", copyChat)
            .toString()
        try {
            post("/etern/companions/${java.net.URLEncoder.encode(sourceId, "UTF-8")}/duplicate", device, body)
            return true
        } catch (e: GatewayException) {
            // The id already existing locally is fine: the row is there, and a
            // later publish turns it into a plain rename.
            if (e.message?.contains("already exists") == true) return true
            throw e
        }
    }

    // -- shared model settings -------------------------------------------------

    /** The shared high-power settings (context cap, thinking, effort). */
    fun getSharedSettings(): String {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        return get("/etern/settings", device)
    }

    /** Pushes the shared high-power settings; last write wins. */
    fun putSharedSettings(contextCap: Int, thinking: String, effort: String): String {
        val device = prefs.device
            ?: throw GatewayException(message = "not paired")
        return put(
            "/etern/settings",
            device,
            JSONObject()
                .put("context_cap", contextCap)
                .put("thinking", thinking)
                .put("effort", effort)
                .toString(),
        )
    }

    // -- memory editor ---------------------------------------------------------

    /** `MEMORY.md` and its token count for one companion. */
    fun getMemory(device: DeviceIdentity, companionId: String): String =
        get("/etern/memory?companion_id=" + java.net.URLEncoder.encode(companionId, "UTF-8"), device)

    /** Rewrites a companion's `MEMORY.md`; the gateway backs the previous version up. */
    fun putMemory(device: DeviceIdentity, content: String, companionId: String): String =
        put(
            "/etern/memory",
            device,
            JSONObject().put("content", content).put("companion_id", companionId).toString(),
        )

    // -- journal browsing ------------------------------------------------------

    fun getJournal(device: DeviceIdentity): String = get("/etern/journal", device)

    fun getJournalEntry(device: DeviceIdentity, name: String): String =
        get("/etern/journal/" + java.net.URLEncoder.encode(name, "UTF-8"), device)

    /**
     * Deletes one journal entry. OkHttp has no `delete(String)` for OkHttp's
     * request convention, so the body-less DELETE is built explicitly.
     */
    fun deleteJournalEntry(device: DeviceIdentity, name: String) {
        val (_, c) = client()
        execute(
            c,
            Request.Builder()
                .url(baseUrl() + "/etern/journal/" + java.net.URLEncoder.encode(name, "UTF-8"))
                .header("authorization", "Bearer ${device.token}")
                .delete()
                .build(),
        )
    }

    /**
     * The tool definitions the desktop advertises for proxy execution.
     *
     * These are the *desktop* set because an online phone is talking to the
     * high-power model, and the calls it makes are executed by the desktop's
     * runtime against the desktop jails. A phone that is offline never asks:
     * it builds the reduced edge set locally.
     */
    fun getTools(device: DeviceIdentity): String = get("/etern/tools", device)

    /**
     * Runs tool calls on the desktop's runtime.
     *
     * Per-call failures come back as HTTP 200 with `{"ok":false,...}` entries so
     * the harness can feed the error to the model for its single retry; only a
     * malformed request raises [GatewayException].
     */
    fun executeToolCalls(device: DeviceIdentity, bodyJson: String): String =
        post("/etern/tools/execute", device, bodyJson)

    /**
     * Stores a picture in the desktop's `images/` sandbox and returns its
     * sandbox-relative path, which the caller puts in the message as `[[path]]`.
     */
    fun uploadImage(device: DeviceIdentity, dataBase64: String, name: String?): String {
        val body = JSONObject()
            .put("data", dataBase64)
            .apply { if (name != null) put("name", name) }
        return post("/etern/images", device, body.toString())
    }

    /**
     * A stored picture as a `data:` URL, or null when it cannot be had.
     *
     * Null rather than an exception: an attachment that went missing on the
     * desktop must not fail the turn, it just stays text in the transcript.
     */
    fun fetchImage(device: DeviceIdentity, path: String): String? {
        if (!path.startsWith("images/") || path.contains("..")) return null
        val (_, c) = client()
        return try {
            c.newCall(
                Request.Builder()
                    .url("${baseUrl()}/etern/images/$path")
                    .header("authorization", "Bearer ${device.token}")
                    .build(),
            ).execute().use { resp ->
                if (!resp.isSuccessful) return null
                val bytes = resp.body?.bytes() ?: return null
                if (bytes.size > MAX_INLINE_IMAGE_BYTES) return null
                val mime = resp.header("content-type") ?: "application/octet-stream"
                "data:$mime;base64,${android.util.Base64.encodeToString(bytes, android.util.Base64.NO_WRAP)}"
            }
        } catch (e: java.io.IOException) {
            null
        } catch (e: javax.net.ssl.SSLException) {
            null
        }
    }

    /**
     * Streaming chat completion. Returns the raw SSE body as a cold flow of
     * `data:` payloads; the caller assembles deltas.
     */
    /**
     * The in-flight stream, so [cancelActive] can hang it up when the user
     * stops a turn. Only one chat stream runs at a time.
     */
    @Volatile
    private var activeCall: okhttp3.Call? = null

    /**
     * Latched by [cancelActive] so the socket error it provokes is reported as a
     * stop rather than a network fault. OkHttp words that error differently per
     * protocol version ("Canceled" over HTTP/1, "stream was reset: CANCEL" over
     * HTTP/2), so it cannot be recognised from the message.
     */
    @Volatile
    var cancelledByUser = false
        private set

    /** Aborts the in-flight [chatStream]. Safe when nothing is streaming. */
    fun cancelActive() {
        cancelledByUser = true
        activeCall?.cancel()
    }

    suspend fun chatStream(
        device: DeviceIdentity,
        bodyJson: String,
        onDelta: (String) -> Unit,
    ): Boolean {
        val (_, c) = streamClient()
        cancelledByUser = false
        val request = Request.Builder()
            .url(baseUrl() + "/v1/chat/completions")
            .header("authorization", "Bearer ${device.token}")
            .header("accept", "text/event-stream")
            .post(bodyJson.toRequestBody(json))
            .build()

        val call = c.newCall(request)
        activeCall = call
        // A stop that landed between rounds, before this call existed, still applies.
        if (cancelledByUser) call.cancel()
        try {
            call.execute().use { resp ->
                if (!resp.isSuccessful) {
                    // The engine words every failure it raises ("request exceeds the
                    // context window", vision errors, bad tool shape); discarding the
                    // body left the phone with a bare "HTTP 400" and no way to act.
                    val detail = runCatching { resp.body?.string().orEmpty().take(300) }.getOrDefault("")
                    throw GatewayException(
                        resp.code,
                        "chat failed: HTTP ${resp.code}" + detail.replace('\n', ' ').let { if (it.isBlank()) "" else ": $it" },
                    )
                }
                val source = resp.body?.source()
                    ?: throw GatewayException(message = "chat returned no body")
                var done = false
                while (!done) {
                    val line = source.readUtf8Line() ?: break
                    if (!line.startsWith("data:")) continue
                    val payload = line.substring(5).trim()
                    if (payload.isEmpty() || payload == "[DONE]") {
                        done = payload == "[DONE]"
                        continue
                    }
                    onDelta(payload)
                }
                return true
            }
        } finally {
            activeCall = null
        }
    }

    private fun execute(client: OkHttpClient, request: Request): String {
        try {
            client.newCall(request).execute().use { resp ->
                val body = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) {
                    throw GatewayException(resp.code, "HTTP ${resp.code}: ${body.take(300)}")
                }
                return body
            }
        } catch (e: GatewayException) {
            throw e
        } catch (e: java.io.IOException) {
            throw GatewayException(message = "network: ${e.message}", cause = e)
        } catch (e: javax.net.ssl.SSLException) {
            throw GatewayException(message = "tls: ${e.message}", cause = e)
        }
    }

    private companion object {
        const val READ_TIMEOUT_SECONDS = 180L

        /**
         * Long enough for a full 200k-context prefill plus a long reply with no
         * intermediate bytes. Silence is not death: only a stream that stops for
         * this long is treated as a lost connection.
         */
        const val STREAM_READ_TIMEOUT_SECONDS = 900L

        /** Same ceiling as the desktop shell, so both tiers inline the same pictures. */
        val MAX_INLINE_IMAGE_BYTES = ImageRefs.MAX_INLINE_IMAGE_BYTES
    }
}
