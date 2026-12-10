/**
 * Helpers for building and validating WCAG 2.2 SC 2.5.3 (Label in Name)
 * compliant accessible names.
 *
 * Speech-input users activate controls by speaking the visible text rendered on
 * screen. When a control sets a custom `aria-label`, placing the exact visible
 * tokens first (Technique G208 / G211) ensures voice-control commands match on
 * the first try while still allowing trailing context for screen readers.
 */

export type LabelToken = string | number | null | undefined | false;
export type LabelInput = LabelToken | readonly LabelToken[];

function collapseWhitespace(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function flattenTokens(input: LabelInput): string[] {
  const list = Array.isArray(input) ? input : [input];
  const out: string[] = [];
  for (const token of list) {
    if (token === null || token === undefined || token === false) continue;
    const normalized = collapseWhitespace(String(token));
    if (normalized.length > 0) out.push(normalized);
  }
  return out;
}

/**
 * Joins visible label tokens with single spaces, skipping empty or falsey
 * entries so no stray punctuation is inserted between rendered tokens.
 */
export function visibleLabel(...parts: readonly LabelToken[]): string {
  return flattenTokens(parts).join(" ");
}

/**
 * Builds an accessible name that begins with the exact visible label text
 * (WCAG 2.2 Technique G208 / G211), followed by optional trailing context
 * separated by a comma so screen readers pause naturally after the visible
 * label without breaking voice-control prefix matching.
 */
export function accessibleName(visible: LabelInput, context?: LabelInput): string {
  const leading = flattenTokens(visible).join(" ");
  const trailing = context === undefined ? "" : flattenTokens(context).join(", ");
  if (!leading) return trailing;
  if (!trailing) return leading;
  return `${leading}, ${trailing}`;
}

/**
 * Normalizes text for WCAG 2.2 SC 2.5.3 comparison: lowercases, replaces
 * non-alphanumeric punctuation with spaces, and collapses whitespace, matching
 * how speech-input engines and axe-core's `label-content-name-mismatch` rule
 * compare visible labels against accessible names.
 */
export function normalizeAccessibleText(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .replace(/\s+/g, " ")
    .trim();
}

/**
 * Returns true when `accName` contains `visibleText` after SC 2.5.3
 * normalization (empty visible text always passes because SC 2.5.3 applies
 * only to controls with visible text labels).
 */
export function hasLabelInName(visibleText: string, accName: string): boolean {
  const normalizedVisible = normalizeAccessibleText(visibleText);
  if (!normalizedVisible) return true;
  const normalizedName = normalizeAccessibleText(accName);
  return normalizedName.includes(normalizedVisible);
}

/**
 * Returns true when `accName` starts with `visibleText` after whitespace and
 * case normalization (WCAG 2.2 Understanding SC 2.5.3 best practice).
 */
export function startsWithVisibleLabel(visibleText: string, accName: string): boolean {
  const normalizedVisible = collapseWhitespace(visibleText).toLowerCase();
  if (!normalizedVisible) return true;
  const normalizedName = collapseWhitespace(accName).toLowerCase();
  if (normalizedName.startsWith(normalizedVisible)) return true;
  // Fall back to punctuation-normalized prefix comparison when visible text
  // includes decorative separators like middle dots or colons.
  const normVis = normalizeAccessibleText(visibleText);
  if (!normVis) return true;
  return normalizeAccessibleText(accName).startsWith(normVis);
}

/**
 * Formats an accessible name (`aria-label`) so the control's visible label text
 * appears verbatim at the start, satisfying WCAG 2.2 SC 2.5.3 (Label in Name)
 * and Technique G208 for speech-input activation.
 */
export function formatLabelInName(visibleText: string, suffix?: string | null): string {
  const visible = visibleText.trim();
  const detail = suffix?.trim() ?? "";
  if (!visible) return detail;
  if (!detail) return visible;
  return `${visible} ${detail}`;
}

/**
 * Formats an accessible name for a metric control whose visible label precedes
 * its numeric value (for example `"Changed"` + `12` -> `"Changed 12"`).
 */
export function formatMetricLabel(
  label: string,
  value: number | string | null | undefined,
): string {
  const formattedValue =
    value === null || value === undefined || value === ""
      ? "unknown"
      : String(value);
  return formatLabelInName(label, formattedValue);
}
