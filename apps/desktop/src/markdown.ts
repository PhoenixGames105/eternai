/**
 * A tiny, dependency-free Markdown renderer for chat bubbles.
 *
 * Deliberately narrow: fenced code blocks, GFM tables, inline code, and
 * text escaping. No links, no bold/italic — models that need emphasis can
 * use code or tables, and every extra construct is another way to render
 * untrusted model output as real markup. Output is built with DOM nodes
 * and `textContent`, never `innerHTML`, so a hostile reply can never
 * inject anything.
 */

/** One parsed reply: alternating plain-text and table segments. */
export type Segment =
  | { kind: "text"; text: string }
  | { kind: "table"; header: string[]; rows: string[][] };

const FENCE = /^\s*```/;
const TABLE_SEP = /^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$/;

function splitRow(line: string): string[] {
  let s = line.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|")) s = s.slice(0, -1);
  // Cells are split on unescaped pipes; an escaped `\|` stays inside the cell.
  const cells: string[] = [];
  let current = "";
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === "\\" && s[i + 1] === "|") {
      current += "|";
      i++;
    } else if (ch === "|") {
      cells.push(current.trim());
      current = "";
    } else {
      current += ch;
    }
  }
  cells.push(current.trim());
  return cells;
}

function isTableSeparator(line: string): boolean {
  return line.includes("-") && TABLE_SEP.test(line);
}

/**
 * Splits reply text into text and table segments. Fenced code blocks are
 * left as plain text — the caller shows them as-is, which is also what
 * stops a table inside a fence from being mistaken for a real table.
 */
export function parseSegments(text: string): Segment[] {
  const lines = text.split("\n");
  const segments: Segment[] = [];
  let plain: string[] = [];

  const flush = () => {
    if (plain.length) {
      segments.push({ kind: "text", text: plain.join("\n") });
      plain = [];
    }
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];

    // Fenced code: consume until the closing fence (or end of text).
    if (FENCE.test(line)) {
      const block = [line];
      i++;
      while (i < lines.length && !FENCE.test(lines[i])) {
        block.push(lines[i]);
        i++;
      }
      if (i < lines.length) block.push(lines[i]);
      plain.push(block.join("\n"));
      continue;
    }

    // A table starts at a header row followed by a `-` separator row.
    if (
      line.includes("|") &&
      i + 1 < lines.length &&
      lines[i + 1].includes("-") &&
      isTableSeparator(lines[i + 1])
    ) {
      const header = splitRow(line);
      const rows: string[][] = [];
      let j = i + 2;
      while (j < lines.length && lines[j].includes("|") && lines[j].trim() !== "") {
        rows.push(splitRow(lines[j]));
        j++;
      }
      if (rows.length > 0) {
        flush();
        segments.push({ kind: "table", header, rows });
        i = j - 1;
        continue;
      }
    }

    plain.push(line);
  }
  flush();
  return segments;
}

/** True when the text is worth a structured render pass. */
export function mayContainMarkdown(text: string): boolean {
  return text.includes("|") || text.includes("```");
}

/**
 * Appends one text segment to [el], turning `inline code` spans into
 * `<code>` elements. Plain characters go in as text nodes.
 */
export function appendInlineText(el: HTMLElement, text: string) {
  const parts = text.split("`");
  parts.forEach((part, index) => {
    if (index % 2 === 1) {
      const code = document.createElement("code");
      code.textContent = part;
      el.appendChild(code);
    } else if (part) {
      el.appendChild(document.createTextNode(part));
    }
  });
}

/** Builds a GFM table element; cells hold inline text (with `code` spans). */
export function buildTable(header: string[], rows: string[][]): HTMLElement {
  const table = document.createElement("table");
  table.className = "md-table";

  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  header.forEach((cell) => {
    const th = document.createElement("th");
    appendInlineText(th, cell);
    headRow.appendChild(th);
  });
  thead.appendChild(headRow);
  table.appendChild(thead);

  const tbody = document.createElement("tbody");
  rows.forEach((row) => {
    const tr = document.createElement("tr");
    // A short row is padded so misaligned markdown still renders.
    for (let c = 0; c < header.length; c++) {
      const td = document.createElement("td");
      appendInlineText(td, row[c] ?? "");
      tr.appendChild(td);
    }
    tbody.appendChild(tr);
  });
  table.appendChild(tbody);
  return table;
}