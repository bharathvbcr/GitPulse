/**
 * Shared DOM text sanitization and untrusted-data framing helpers for browser
 * element handoffs (`elementPicker.ts`, `browserSession.ts`, `handoff.ts`).
 *
 * Every field extracted from a web page is untrusted: it may contain ASCII C0,
 * DEL, or C1 control characters (which can drive terminal emulators via CSI /
 * OSC sequences like 0x9b / 0x9d) or prompt-injection attempts trying to close
 * the framing delimiter. Control characters are stripped first, and any opening
 * or closing tag matching `DOM_FRAME_TAG` is neutralized afterward, following
 * the XML-style framing convention in `src/lib/mavi/sharedContext.ts`.
 */

export const DOM_FRAME_TAG = "browser-element";

/** Matches ASCII C0 controls (`\x00-\x1f`), DEL (`\x7f`), and C1 controls (`\x80-\x9f`). */
export const ALL_CONTROL_CHARS = /[\x00-\x1f\x7f-\x9f]+/g;

/** Matches C0/DEL/C1 controls other than LF (`\n`), for multi-line Mavi framing. */
const MULTILINE_CONTROL_CHARS = /[\x00-\x09\x0b\x0c\x0e-\x1f\x7f-\x9f]+/g;

const FRAME_TAG_PATTERN = new RegExp(`<(\\/?)${DOM_FRAME_TAG}\\b`, "gi");
const FRAME_TAG_PREFIX_PATTERN = new RegExp(`<(\\/?)${DOM_FRAME_TAG}`, "gi");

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

/**
 * Neutralizes any `<browser-element` or `</browser-element` sequence inside
 * untrusted page content so a page cannot close or spoof the untrusted block.
 */
export function escapeDomFrameTag(raw: string): string {
  return raw
    .replace(FRAME_TAG_PATTERN, "<$1browser_element")
    .replace(FRAME_TAG_PREFIX_PATTERN, "<$1browser_element");
}

/**
 * Wraps untrusted DOM metadata in a strictly single-line `<browser-element>`
 * tagged frame with all C0/DEL/C1 control characters removed and closing tags
 * neutralized.
 */
export function frameUntrustedDomInline(body: string): string {
  const clean = escapeDomFrameTag(
    body.replace(ALL_CONTROL_CHARS, " ").replace(/ {2,}/g, " ").trim(),
  );
  return clean ? `<${DOM_FRAME_TAG}>${clean}</${DOM_FRAME_TAG}>` : "";
}

/**
 * Wraps untrusted DOM metadata in a multi-line `<browser-element>` tagged
 * block for Mavi composer drafts, normalizing line endings, stripping all
 * C0/DEL/C1 control characters (other than LF), and neutralizing closing tags.
 */
export function frameUntrustedDomBlock(body: string): string {
  const normalized = body
    .replace(/\r\n?/g, "\n")
    .replace(MULTILINE_CONTROL_CHARS, " ")
    .trim();
  const clean = escapeDomFrameTag(normalized);
  return clean ? `<${DOM_FRAME_TAG}>\n${clean}\n</${DOM_FRAME_TAG}>` : "";
}
