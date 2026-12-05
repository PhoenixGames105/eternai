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
    fun paddedTableAlignsEveryRowToItsWidestCell() {
        val table = paddedTable(
            listOf("Name", "Qty"),
            listOf(
                listOf("Apples", "3"),
                listOf("Watermelons", "5"),
                listOf("", "7"),
            ),
        )
        // Header + 3 rows, every row the same width per column.
        assertEquals(4, table.rows.size)
        val nameWidth = table.rows[0][0].length
        val qtyWidth = table.rows[0][1].length
        table.rows.forEachIndexed { i, row ->
            assertEquals("row $i name", nameWidth, row[0].length)
            assertEquals("row $i qty", qtyWidth, row[1].length)
        }
        // Column 0 is sized by "Watermelons"; column 1 by its header.
        assertEquals("Watermelons".length + TABLE_PAD * 2, nameWidth)
        assertEquals("Qty".length + TABLE_PAD * 2, qtyWidth)
        assertTrue(table.rows[1][0].contains("Apples"))
        assertTrue(table.rows[3][0].isBlank())
    }

    @Test
    fun paddedTableWrapsVeryLongCells() {
        val long = "x".repeat(60)
        val table = paddedTable(listOf("Col"), listOf(listOf(long)))
        // 60 chars at a 24-char wrap = 3 lines, none truncated.
        assertEquals(4, table.rows.size)
        assertEquals(3, table.rows.drop(1).size)
        val joined = table.rows.drop(1).joinToString("") { row -> row.joinToString("").trim() }
        assertEquals(long, joined)
    }

    @Test
    fun wrappedCellLinesShareOneRowStripe() {
        val table = paddedTable(
            listOf("Col"),
            listOf(
                listOf("short"),
                listOf("a".repeat(60)),
                listOf("another short one"),
            ),
        )
        // Header, 1 line, 3 wrapped lines, 1 line.
        assertEquals(6, table.rows.size)
        // Every screen line of the wrapped cell owns data row 2.
        assertEquals(listOf(0, 1, 2, 2, 2, 3), table.rowIndexes)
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