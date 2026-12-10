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
