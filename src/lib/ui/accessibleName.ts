/**
 * Accessible-name conventions for Waylode interactive controls.
 *
 * Prefer native DOM text over `aria-label` so that every button's accessible
 * name automatically stays in sync with its visible label and satisfies
 * WCAG 2.2 SC 2.5.3 (Label in Name):
 *
 * - Technique G211: Match the accessible name to the visible label by letting
 *   native DOM text compute the name and marking decorative icons
 *   `aria-hidden="true"`.
 * - Technique G208: When extra screen-reader context is needed, append a
 *   `.sr-only` span after the visible text (or prepend `.sr-only` before a
 *   numeric badge on an icon button) rather than overriding the button with
 *   `aria-label`.
 * - Responsive icon-only collapse (Failure F111): Use `sr-only sm:not-sr-only`
 *   instead of `hidden sm:inline` so WebKit and Chromium keep the label in the
 *   accessibility tree at narrow viewports.
 * - Rare `aria-label` fallback: When a control genuinely must set `aria-label`
 *   over visible text, compose it with `withLabelInName(visibleLabel, context)`
 *   so the accessible name always starts with the exact visible text in order.
 */

function normalizeLabelWhitespace(value: string): string {
  return value.replace(/\s+/g, " ").trim();
}

/**
 * Compose an `aria-label` that begins with `visibleLabel` in visual order,
 * preserving WCAG 2.2 SC 2.5.3 Label in Name when `aria-label` cannot be
 * replaced by native DOM text plus `.sr-only` spans.
 */
export function withLabelInName(visibleLabel: string, context?: string): string {
  const visible = normalizeLabelWhitespace(visibleLabel);
  const extra = context ? normalizeLabelWhitespace(context) : "";
  if (!visible) return extra;
  if (!extra) return visible;
  const startsWithPunctuation = /^[,:;—–\-)]/.test(extra);
  return startsWithPunctuation ? `${visible}${extra}` : `${visible} ${extra}`;
}

/**
 * Check whether `accessibleName` contains `visibleLabel` as a contiguous
 * case-insensitive substring after whitespace normalization (WCAG 2.2 SC 2.5.3).
 */
export function containsVisibleLabel(accessibleName: string, visibleLabel: string): boolean {
  const visible = normalizeLabelWhitespace(visibleLabel).toLowerCase();
  if (!visible) return true;
  const accessible = normalizeLabelWhitespace(accessibleName).toLowerCase();
  return accessible.includes(visible);
}
