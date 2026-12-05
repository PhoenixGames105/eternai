package dev.eternai.app.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MarkdownTest {

    @Test
    fun plainTextHasNoTables() {
        val segments = Markdown.parse("Just a reply.\nNothing special | here though.")
        assertEquals(1, segments.size)
        assertEquals("Just a reply.\nNothing special | here though.", (segments[0] as Segment.Text).text)
        assertFalse(Markdown.mayContainMarkdown("no marks at all"))
    }

    @Test
    fun parsesHeaderAndRows() {
        val text = """
            Here is a table:
            | Name | Qty |
            |------|-----|
            | Apples | 3 |
            | Pears | 5 |
            and some prose.
        """.trimIndent()
        val segments = Markdown.parse(text)
        assertEquals(3, segments.size)
        val table = segments[1] as Segment.Table
        assertEquals(listOf("Name", "Qty"), table.header)
        assertEquals(listOf(listOf("Apples", "3"), listOf("Pears", "5")), table.rows)
        assertTrue((segments[0] as Segment.Text).text.contains("Here is a table:"))
        assertTrue((segments[2] as Segment.Text).text.contains("and some prose."))
    }

    @Test
    fun separatorWithoutHeaderIsPlainText() {
        val segments = Markdown.parse("| a | b |\n")
        assertEquals(1, segments.size)
        assertTrue(segments[0] is Segment.Text)
    }

    @Test
    fun tableInsideFenceStaysPlain() {
        val text = """
            ```
            | a | b |
            |---|---|
            ```
        """.trimIndent()
        val segments = Markdown.parse(text)
        assertEquals(1, segments.size)
        assertTrue(segments[0] is Segment.Text)
        assertTrue((segments[0] as Segment.Text).text.contains("|---|---|"))
    }

    @Test
    fun escapedPipeStaysInsideCell() {
        // Built char by char: the escape is a literal backslash + pipe.
        // A backslash-quoted string keeps this exact even on odd editors.
        val bs = '\u005C'
        val row = "| a $bs| b |"
        val text = listOf("| Col |", "|-----|", row).joinToString("\n")
        val segments = Markdown.parse(text)
        assertEquals(1, segments.size)
        val table = segments[0] as Segment.Table
        assertEquals("Col", table.header[0])
        assertEquals("a | b", table.rows[0][0])
    }
}