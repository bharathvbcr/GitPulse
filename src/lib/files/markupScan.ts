/**
 * Shared low-level markup scanning and non-overlapping text-edit helpers.
 *
 * Intentionally excludes tag-name predicates (`isTagNameStart`, `isTagNameChar`)
 * because HTML and XML/SVG tag-name character rules differ.
 */

export interface TextEdit {
  readonly start: number;
  readonly end: number;
  readonly replacement: string;
}

/** Escapes `&`, `"`, `<`, and `>` for safe insertion into a double-quoted markup attribute. */
export function escapeMarkupAttrValue(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/** True for ASCII whitespace characters recognized inside HTML and XML tags. */
export function isAsciiSpace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

/** True for code units that terminate an attribute name token inside a tag. */
export function isAttrNameStop(code: number): boolean {
  return (
    isAsciiSpace(code) ||
    code === 61 || // =
    code === 62 || // >
    code === 47 || // /
    code === 34 || // "
    code === 39 // '
  );
}

/**
 * Finds the closing `>` of a tag starting at `from`, skipping over double- and
 * single-quoted attribute values so `alt="a > b"` never terminates the tag early.
 */
export function findTagEnd(markup: string, from: number): number {
  let quote = 0;
  for (let i = from; i < markup.length; i++) {
    const code = markup.charCodeAt(i);
    if (quote !== 0) {
      if (code === quote) quote = 0;
      continue;
    }
    if (code === 34 || code === 39) {
      quote = code;
    } else if (code === 62) {
      return i;
    }
  }
  return -1;
}

/**
 * Applies a set of offset-based text edits in ascending order, skipping any
 * edit whose start overlaps a previously applied edit.
 */
export function applyTextEdits(source: string, edits: readonly TextEdit[]): string {
  if (edits.length === 0) return source;
  const sorted = [...edits].sort((a, b) => a.start - b.start || a.end - b.end);
  let out = "";
  let cursor = 0;
  for (const edit of sorted) {
    if (edit.start < cursor) continue;
    out += source.slice(cursor, edit.start);
    out += edit.replacement;
    cursor = edit.end;
  }
  out += source.slice(cursor);
  return out;
}
