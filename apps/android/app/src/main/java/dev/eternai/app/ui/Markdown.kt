package dev.eternai.app.ui

/**
 * A minimal Markdown-table parser for chat bubbles.
 *
 * Mirrors `apps/desktop/src/markdown.ts`: a table is a header row of pipes
 * followed by a `-`-only separator row. Fenced code blocks are left as plain
 * text, which also stops a table inside a fence from being mistaken for a
 * real one. No other markup is interpreted — the reply is untrusted output
 * and the renderer only ever builds `Text` composables.
 */

/** One parsed reply: alternating plain-text and table segments. */
internal sealed class Segment {
    data class Text(val text: String) : Segment()
    data class Table(val header: List<String>, val rows: List<List<String>>) : Segment()
}

internal object Markdown {

    private val SEPARATOR = Regex("""^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$""")
    private val FENCE = Regex("""^\s*```""")

    /** True when the text is worth a structured render pass. */
    fun mayContainMarkdown(text: String): Boolean =
        text.contains('|') || text.contains("```")

    fun parse(text: String): List<Segment> {
        val lines = text.split('\n')
        val segments = mutableListOf<Segment>()
        val plain = StringBuilder()

        fun flush() {
            if (plain.isNotEmpty()) {
                segments += Segment.Text(plain.toString())
                plain.setLength(0)
            }
        }

        var i = 0
        while (i < lines.size) {
            val line = lines[i]

            // Fenced code: consume until the closing fence (or end of text).
            if (FENCE.containsMatchIn(line)) {
                plain.append(line).append('\n')
                i++
                while (i < lines.size && !FENCE.containsMatchIn(lines[i])) {
                    plain.append(lines[i]).append('\n')
                    i++
                }
                if (i < lines.size) {
                    plain.append(lines[i])
                    i++
                }
                continue
            }

            // A table starts at a header row followed by a `-` separator row.
            if (
                line.contains('|') &&
                i + 1 < lines.size &&
                lines[i + 1].contains('-') &&
                SEPARATOR.matches(lines[i + 1])
            ) {
                val header = splitRow(line)
                val rows = mutableListOf<List<String>>()
                var j = i + 2
                while (j < lines.size && lines[j].contains('|') && lines[j].isNotBlank()) {
                    rows += splitRow(lines[j])
                    j++
                }
                if (rows.isNotEmpty()) {
                    flush()
                    segments += Segment.Table(header, rows)
                    i = j
                    continue
                }
            }

            plain.append(line)
            if (i < lines.size - 1) plain.append('\n')
            i++
        }
        flush()
        return segments
    }

    /**
     * Splits one table row on unescaped pipes; an escaped `\|` stays inside
     * the cell. Same convention as the desktop parser.
     */
    private fun splitRow(line: String): List<String> {
        var s = line.trim()
        if (s.startsWith("|")) s = s.substring(1)
        if (s.endsWith("|")) s = s.substring(0, s.length - 1)
        val cells = mutableListOf<String>()
        var current = StringBuilder()
        var i = 0
        while (i < s.length) {
            val ch = s[i]
            if (ch == '\\' && i + 1 < s.length && s[i + 1] == '|') {
                current.append('|')
                i += 2
            } else if (ch == '|') {
                cells += current.toString().trim()
                current = StringBuilder()
                i++
            } else {
                current.append(ch)
                i++
            }
        }
        cells += current.toString().trim()
        return cells
    }
}