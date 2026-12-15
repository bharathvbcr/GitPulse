export function coverageBarColor(percentage: number): string {
  const pct = Number.isFinite(percentage) && percentage >= 0 ? percentage : 0;
  if (pct >= 80) return "#34d399";
  if (pct >= 50) return "#fbbf24";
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

export function formatRelativeAge(
  mtimeMs: number | null | undefined,
  nowMs: number = Date.now(),
): string | null {
  if (typeof mtimeMs !== "number" || !Number.isFinite(mtimeMs) || mtimeMs <= 0) {
    return null;
  }
  const diffSec = Math.max(0, Math.floor((nowMs - mtimeMs) / 1000));
  if (diffSec < 60) return "just now";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return `${diffDay}d ago`;
}
