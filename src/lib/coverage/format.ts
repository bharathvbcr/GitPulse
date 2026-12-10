export function coverageBarColor(
  percentage: number,
  passThreshold = 80,
  warnThreshold = 50,
): string {
  const pct = Number.isFinite(percentage) && percentage >= 0 ? percentage : 0;
  const pass = Number.isFinite(passThreshold)
    ? Math.min(100, Math.max(0, passThreshold))
    : 80;
  const rawWarn = Number.isFinite(warnThreshold)
    ? Math.min(100, Math.max(0, warnThreshold))
    : 50;
  const warn = Math.min(rawWarn, pass);
  if (pct >= pass) return "#34d399";
  if (pct >= warn) return "#fbbf24";
  return "#f87171";
}

export function coverageHitClass(hits: number | undefined): string {
  if (hits === undefined || !Number.isFinite(hits) || hits < 0) return "";
  if (hits > 0) return "bg-ok/15";
  return "bg-danger/20";
}

export function formatCoveragePercent(percentage: number): string {
  if (!Number.isFinite(percentage)) return "0.0%";
  return `${Math.max(0, percentage).toFixed(1)}%`;
}
