package dev.eternai.app.engine

import dev.eternai.core.MessageDto
import org.json.JSONArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Pins the Kotlin/Rust twin behaviour.
 *
 * These cases mirror the ones in `crates/etern-core/src/images.rs`; if the two
 * ever disagree, the desktop and the phone disagree about which pictures are in
 * context, which is exactly the failure the design is built to avoid.
 */
class ImageRefsTest {

    private fun url(path: String) = "data:image/png;base64," + path.length

    @Test
    fun references_are_extracted_in_order_without_duplicates() {
        val text = "look [[images/a.png]] and [[images/b.jpg]] again [[images/a.png]]"
        assertEquals(listOf("images/a.png", "images/b.jpg"), ImageRefs.refs(text))
    }

    @Test
    fun only_paths_in_the_image_directory_are_references() {
        assertEquals(emptyList<String>(), ImageRefs.refs("secret [[memory/MEMORY.md]]"))
        assertEquals(emptyList<String>(), ImageRefs.refs("plain [[images]]"))
        assertEquals(emptyList<String>(), ImageRefs.refs("escape [[images/../secret.txt]]"))
        assertEquals(emptyList<String>(), ImageRefs.refs("absolute [[C:/windows/a.png]]"))
        assertFalse(ImageRefs.isReference("images/a..b.png"))
        assertFalse(ImageRefs.isReference("images//a.png"))
    }

    @Test
    fun prose_mentioning_a_path_is_not_an_attachment() {
        assertEquals(emptyList<String>(), ImageRefs.refs("I saved it to images/a.png"))
    }

    @Test
    fun an_unterminated_marker_is_left_alone() {
        assertEquals(emptyList<String>(), ImageRefs.refs("broken [[images/a.png"))
        assertEquals("broken [[images/a.png", ImageRefs.strip("broken [[images/a.png"))
    }

    @Test
    fun expand_builds_a_multimodal_array_with_the_text_first() {
        val parts = ImageRefs.expand("what is this [[images/a.png]]?", ::url)!!
        assertEquals(2, parts.length())
        assertEquals("text", parts.getJSONObject(0).getString("type"))
        assertEquals("what is this ?", parts.getJSONObject(0).getString("text"))
        assertEquals("image_url", parts.getJSONObject(1).getString("type"))
        assertEquals(
            "data:image/png;base64,12",
            parts.getJSONObject(1).getJSONObject("image_url").getString("url"),
        )
    }

    @Test
    fun expand_returns_none_when_there_is_nothing_to_attach() {
        assertNull(ImageRefs.expand("no images here") { null })
        // A reference whose bytes are gone must not fail the request.
        assertNull(ImageRefs.expand("gone [[images/a.png]]") { null })
    }

    @Test
    fun only_the_newest_references_survive_the_cap() {
        val contents = listOf("first [[images/1.png]]", "second [[images/2.png]]", "third [[images/3.png]]")
        val stale = ImageRefs.staleRefs(contents, 2)
        assertEquals(listOf("images/1.png"), stale)
        assertEquals("first", ImageRefs.removeRefs(contents[0], stale))
        assertEquals(contents[1], ImageRefs.removeRefs(contents[1], stale))
    }

    @Test
    fun a_message_straddling_the_cut_keeps_its_newest_pictures() {
        val stale = ImageRefs.staleRefs(listOf("[[images/1.png]] [[images/2.png]] [[images/3.png]]"), 2)
        assertEquals(listOf("images/1.png"), stale)
    }

    @Test
    fun a_vision_request_sends_the_picture_and_drops_the_marker() {
        val wire = wireMessages(
            listOf(MessageDto("user", "what is in this [[images/a.png]]", null, null, null, null)),
            vision = true,
            dataUrl = ::url,
        )
        val content = wire.getJSONObject(0).get("content")
        assertTrue(content is JSONArray)
        val parts = content as JSONArray
        assertEquals("what is in this", parts.getJSONObject(0).getString("text"))
        assertEquals("image_url", parts.getJSONObject(1).getString("type"))
    }

    @Test
    fun a_non_vision_engine_gets_the_plain_string() {
        val wire = wireMessages(
            listOf(MessageDto("user", "what is in this [[images/a.png]]", null, null, null, null)),
            vision = false,
            dataUrl = ::url,
        )
        assertEquals("what is in this [[images/a.png]]", wire.getJSONObject(0).getString("content"))
    }

    @Test
    fun a_missing_picture_degrades_to_prose_instead_of_failing() {
        val wire = wireMessages(
            listOf(MessageDto("user", "look [[images/gone.png]] please", null, null, null, null)),
            vision = true,
            dataUrl = { null },
        )
        assertEquals("look  please", wire.getJSONObject(0).getString("content"))
    }

    @Test
    fun only_the_newest_pictures_are_re_sent() {
        val messages = (1..6).map { MessageDto("user", "shot $it [[images/$it.png]]", null, null, null, null) }
        val wire = wireMessages(messages, vision = true, dataUrl = ::url)
        // The four newest carry a multimodal array; the two oldest are reduced to
        // their prose, marker and all, exactly as the desktop shell does it.
        assertEquals(6, wire.length())
        assertTrue(wire.getJSONObject(5).get("content") is JSONArray)
        assertTrue(wire.getJSONObject(2).get("content") is JSONArray)
        assertEquals("shot 1", wire.getJSONObject(0).getString("content"))
        assertEquals("shot 2", wire.getJSONObject(1).getString("content"))
    }

    @Test
    fun tool_fields_stay_raw_so_they_replay_byte_for_byte() {
        val calls = """[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{}"}}]"""
        val wire = wireMessages(
            listOf(
                MessageDto("assistant", "", null, calls, null, null),
                MessageDto("tool", "ok", "read_file", null, "c1", null),
            ),
            vision = true,
            dataUrl = ::url,
        )
        assertEquals("c1", wire.getJSONObject(1).getString("tool_call_id"))
        assertEquals("read_file", wire.getJSONObject(1).getString("name"))
        assertEquals("read_file", wire.getJSONObject(0).getJSONArray("tool_calls").getJSONObject(0)
            .getJSONObject("function").getString("name"))
    }
}
