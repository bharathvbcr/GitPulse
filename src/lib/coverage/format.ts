import {
  DEFAULT_COVERAGE_PASS_THRESHOLD,
  DEFAULT_COVERAGE_WARN_THRESHOLD,
  normalizeCoverageThresholds,
} from "./thresholds";

export function coverageBarColor(
  percentage: number,
  passThreshold: number = DEFAULT_COVERAGE_PASS_THRESHOLD,
  warnThreshold: number = DEFAULT_COVERAGE_WARN_THRESHOLD,
): string {
  const pct = Number.isFinite(percentage) && percentage >= 0 ? percentage : 0;
  const { pass, warn } = normalizeCoverageThresholds({ pass: passThreshold, warn: warnThreshold });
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
