/**
 * Helpers for WCAG 2.2 SC 2.5.3 (Label in Name) compliant accessible names.
 *
 * Speech-input tools (Voice Control, Voice Access, Dragon) activate controls by
 * matching spoken visible labels against the element's accessible name. Putting
 * the exact visible label first (WCAG Technique G208) lets voice commands match
 * on the first try while still giving screen readers concise disambiguating
 * context.
 */

function normalizeWhitespace(value: string): string {
  return value.trim().replace(/\s+/g, " ");
}

/**
 * Composes an `aria-label` that leads with the visible control label and
 * appends optional screen-reader context separated by `", "`.
 */
export function buildAccessibleName(
  visibleLabel: string,
  context?: string | null,
): string {
  const label = normalizeWhitespace(visibleLabel);
  const detail = context ? normalizeWhitespace(context) : "";
  if (!label) return detail;
  if (!detail) return label;
  return `${label}, ${detail}`;
}

/**
 * Checks whether `accessibleName` contains `visibleLabel` using case-insensitive,
 * whitespace-normalized matching per WCAG 2.2 SC 2.5.3.
 */
export function containsVisibleLabel(
  accessibleName: string,
  visibleLabel: string,
): boolean {
  const expected = normalizeWhitespace(visibleLabel).toLowerCase();
  if (!expected) return true;
  const actual = normalizeWhitespace(accessibleName).toLowerCase();
  return actual.includes(expected);
}
