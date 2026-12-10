export interface CoverageColorThresholds {
  pass?: number;
  warn?: number;
}

export function coverageBarColor(
  percentage: number,
  thresholds?: number | CoverageColorThresholds,
): string {
  const pct = Number.isFinite(percentage) && percentage >= 0 ? percentage : 0;
  let pass = 80;
  let warn = 50;
  if (typeof thresholds === "number") {
    if (Number.isFinite(thresholds)) {
      pass = Math.min(100, Math.max(0, thresholds));
      warn = Math.max(0, pass - 30);
    }
  } else if (thresholds && typeof thresholds === "object") {
    if (typeof thresholds.pass === "number" && Number.isFinite(thresholds.pass)) {
      pass = Math.min(100, Math.max(0, thresholds.pass));
    }
    if (typeof thresholds.warn === "number" && Number.isFinite(thresholds.warn)) {
      warn = Math.min(pass, Math.max(0, thresholds.warn));
    } else {
      warn = Math.max(0, pass - 30);
    }
  }
  if (pct + 1e-9 >= pass) return "#34d399";
  if (pct + 1e-9 >= warn) return "#fbbf24";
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
