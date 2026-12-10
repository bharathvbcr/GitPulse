/**
 * Shared low-level markup scanning and text-edit utilities used by HTML and SVG
 * preview sanitizers. Domain-specific tag-name predicates (`isTagNameStart` and
 * `isTagNameChar`) intentionally remain in their respective modules because XML
 * and HTML permit different tag-name characters.
 */

export function isAsciiSpace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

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
 * Finds the closing `>` of an opening tag starting at `from`, skipping over
 * double- and single-quoted attribute values so `alt="a > b"` never terminates
 * the tag prematurely.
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

export function escapeAttrValue(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

export interface TextEdit {
  readonly start: number;
  readonly end: number;
  readonly replacement: string;
}

/**
 * Applies non-overlapping range replacements in a single linear pass after
 * sorting deterministically by `(start, end)`.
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
