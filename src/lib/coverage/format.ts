// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

export function coverageBarColor(percentage: number): string {
  const pct = Number.isFinite(percentage) && percentage >= 0 ? percentage : 0;
  if (pct >= 80) return "rgb(var(--c-ok))";
  if (pct >= 50) return "rgb(var(--c-warn))";
  return "rgb(var(--c-danger))";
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
