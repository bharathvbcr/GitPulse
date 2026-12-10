/**
 * Shared accessible-name helpers that preserve WCAG 2.2 SC 2.5.3 (Label in Name)
 * and SC 4.1.2 (Name, Role, Value) for existing `gp-btn` and `gp-icon-btn`
 * controls without wrapping them in a component layer.
 */

/**
 * Builds an accessible name that always starts with the control's visible label,
 * followed by optional disambiguating context for screen-reader users
 * (WCAG Technique G208 / SC 2.5.3 Understanding).
 *
 * Prefixing with `visibleLabel` ensures voice-control users (macOS Voice Control,
 * Windows Voice Access, Dragon) can activate the control by speaking its visible
 * text while screen-reader users still hear the row or scope context.
 */
export function extendVisibleLabel(visibleLabel: string, context?: string): string {
  const base = visibleLabel.trim();
  const extra = context?.trim() ?? "";
  if (!extra) return base;
  if (!base) return extra;
  return `${base} ${extra}`;
}

/**
 * Formats an icon button's accessible name together with an optional count badge
 * (WCAG Technique ARIA14), e.g. `"Open Diagnostics, 3 errors"`.
 *
 * Callers should mark the visual badge `<span>` or `<b>` with `aria-hidden="true"`
 * so assistive technology does not announce a stray number separately from the
 * formatted count.
 */
export function badgedIconLabel(
  label: string,
  count: number,
  singular: string,
  plural?: string,
): string {
  const base = label.trim();
  if (!Number.isFinite(count) || count <= 0) return base;
  const singularUnit = singular.trim();
  const unit = count === 1 ? singularUnit : (plural?.trim() || `${singularUnit}s`);
  return `${base}, ${count} ${unit}`;
}
