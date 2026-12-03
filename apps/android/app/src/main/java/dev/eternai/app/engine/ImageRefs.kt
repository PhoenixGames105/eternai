package dev.eternai.app.engine

import org.json.JSONArray
import org.json.JSONObject

/**
 * Kotlin twin of `etern_core::images`.
 *
 * A message never carries image bytes: it carries a reference such as
 * `[[images/20260101-090000-photo.png]]`, and the picture lives in the desktop's
 * `images/` sandbox. Only the request sent to a vision engine is expanded into a
 * multimodal `content` array, so the transcript, the sync protocol and the edge
 * window all stay plain text.
 *
 * The rules here must match the Rust exactly, otherwise the two tiers disagree
 * about which pictures are in context. `ImageRefsTest` pins the shared cases.
 */
object ImageRefs {

    /** Marker syntax. Brackets so prose that merely mentions a path is not an attachment. */
    private const val OPEN = "[["
    private const val CLOSE = "]]"

    /** A reference must point here; also blocks smuggling a `memory/` file into a request. */
    const val IMAGE_DIR = "images/"

    /**
     * Pictures re-sent per request. Vision tokens are expensive, so older
     * attachments stay in the transcript as text - which is what the edge model
     * sees anyway. Mirrors `MAX_IMAGES_IN_REQUEST` on the desktop.
     */
    const val MAX_IMAGES_IN_REQUEST = 4

    /** Larger than this and the engine would reject the whole request. */
    const val MAX_INLINE_IMAGE_BYTES = 8 * 1024 * 1024

    private val SAFE_CHARS = Regex("^[A-Za-z0-9/._+@~-]+$")

    /** True when `candidate` is a well-formed reference to a stored image. */
    fun isReference(candidate: String): Boolean {
        val path = candidate.trim()
        if (!path.startsWith(IMAGE_DIR) || path.length <= IMAGE_DIR.length) return false
        return SAFE_CHARS.matches(path) &&
            !path.contains("..") &&
            !path.contains("//") &&
            !path.endsWith("/")
    }

    /** Referenced paths in order of appearance, de-duplicated. */
    fun refs(text: String): List<String> {
        val out = mutableListOf<String>()
        var rest = text
        while (true) {
            val start = rest.indexOf(OPEN)
            if (start < 0) break
            val after = rest.substring(start + OPEN.length)
            val end = after.indexOf(CLOSE)
            if (end < 0) break
            val inner = after.substring(0, end).trim()
            rest = after.substring(end + CLOSE.length)
            if (!isReference(inner)) continue
            if (inner !in out) out.add(inner)
        }
        return out
    }

    /** Every marker removed, prose left behind. */
    fun strip(text: String): String {
        val out = StringBuilder()
        var rest = text
        while (true) {
            val start = rest.indexOf(OPEN)
            if (start < 0) break
            out.append(rest, 0, start)
            val after = rest.substring(start + OPEN.length)
            val end = after.indexOf(CLOSE)
            if (end < 0) {
                // Unterminated marker: keep it verbatim rather than eat the text.
                out.append(OPEN)
                rest = after
            } else {
                rest = after.substring(end + CLOSE.length)
            }
        }
        out.append(rest)
        return out.toString().trim()
    }

    /** References outside a budget of the newest [max], given contents in chronological order. */
    fun staleRefs(contents: List<String>, max: Int): List<String> {
        val perMessage = contents.map { refs(it) }
        val total = perMessage.sumOf { it.size }
        if (total <= max) return emptyList()
        var keep = max
        val stale = mutableListOf<String>()
        for (found in perMessage.asReversed()) {
            if (keep >= found.size) {
                keep -= found.size
                continue
            }
            // This message straddles the cut: keep its last `keep` references.
            stale.addAll(found.subList(0, found.size - keep))
            keep = 0
        }
        return stale
    }

    /** Removes exactly [stale] markers, leaving any others intact. */
    fun removeRefs(text: String, stale: List<String>): String {
        var out = text
        for (path in stale) out = out.replace(OPEN + path + CLOSE, "")
        return if (out != text) out.trim() else out
    }

    /**
     * The multimodal `content` array for `text`, or null when there is nothing to
     * attach (no reference, or no bytes for any of them) and the caller should
     * send the plain string instead.
     *
     * [dataUrl] returns a `data:` URL for a path, or null when the bytes are
     * unavailable - offline, or deleted. A stale reference in old history must
     * not make the whole turn fail, so it simply stays as text.
     */
    fun expand(text: String, dataUrl: (String) -> String?): JSONArray? {
        val found = refs(text)
        if (found.isEmpty()) return null
        val parts = JSONArray()
        val prose = strip(text)
        if (prose.isNotEmpty()) parts.put(JSONObject().put("type", "text").put("text", prose))
        var attached = 0
        for (path in found) {
            val url = dataUrl(path) ?: continue
            parts.put(
                JSONObject()
                    .put("type", "image_url")
                    .put("image_url", JSONObject().put("url", url)),
            )
            attached++
        }
        if (attached == 0) return null
        return parts
    }
}
