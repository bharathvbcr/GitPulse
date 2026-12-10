/**
 * Shared DOM text sanitization for browser element handoffs
 * (`elementPicker.ts`, `browserSession.ts`).
 *
 * Every field extracted from a web page is untrusted: it may contain ASCII C0,
 * DEL, or C1 control characters (which can drive terminal emulators via CSI /
 * OSC sequences like 0x9b / 0x9d). These helpers strip them before the text is
 * placed inside the `[untrusted-browser-element-context: ...]` frame.
 */

/** Matches ASCII C0 controls (`\x00-\x1f`), DEL (`\x7f`), and C1 controls (`\x80-\x9f`). */
export const ALL_CONTROL_CHARS = /[\x00-\x1f\x7f-\x9f]+/g;

/**
 * Strips all C0, DEL, and C1 control characters (`\x00-\x1f`, `\x7f-\x9f`),
 * collapses runs of whitespace to single spaces, trims, and bounds to `maxChars`.
 */
export function sanitizeDomInline(raw: string, maxChars: number): string {
  return raw
    .replace(ALL_CONTROL_CHARS, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, maxChars);
}

/**
 * Strips all C0, DEL, and C1 control characters from a filesystem path without
 * inserting spaces, then trims outer whitespace.
 */
export function sanitizePathInline(raw: string): string {
  return raw.replace(ALL_CONTROL_CHARS, "").trim();
}
