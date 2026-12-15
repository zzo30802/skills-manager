/**
 * One line of a note for a card or a list row: its first line with text,
 * without the Markdown that only marks it up (`# `, `- `, `1. `, `> `).
 */
export function noteSummary(note: string | null | undefined): string | null {
  if (!note) return null;
  for (const raw of note.split(/\r?\n/)) {
    const line = raw
      .trim()
      .replace(/^(?:#{1,6}(?:\s+|$)|>\s*|[-*+](?:\s+(?:\[[ xX]\](?:\s+|$))?|$)|\d+[.)](?:\s+|$))/, "")
      .trim();
    if (line) return line;
  }
  return null;
}

/** An open editor holds text that differs from the saved note. */
export function noteDraftChanged(draft: string | null, note: string | null | undefined): boolean {
  return draft !== null && draft !== (note ?? "");
}
