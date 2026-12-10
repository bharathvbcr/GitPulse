import { formatRelativeTime } from "../format";
import type { CoverageArtifact } from "./types";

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

export function coverageHitClass(hits: number | undefined, stale = false): string {
  if (hits === undefined || !Number.isFinite(hits) || hits < 0) return "";
  if (stale) {
    return hits > 0
      ? "bg-ok/8 border-l-2 border-dashed border-warn/60"
      : "bg-danger/10 border-l-2 border-dashed border-warn/60";
  }
  if (hits > 0) return "bg-ok/15";
  return "bg-danger/20";
}

export function formatCoveragePercent(percentage: number): string {
  if (!Number.isFinite(percentage)) return "0.0%";
  return `${Math.max(0, percentage).toFixed(1)}%`;
}

/**
 * Formats an artifact's disk modification timestamp (Unix epoch ms) as a
 * relative age string (e.g. "5m ago", "just now"), or `null` if unavailable.
 */
export function formatArtifactAge(
  modifiedAtMs: number | null | undefined,
  nowMs = Date.now(),
): string | null {
  if (typeof modifiedAtMs !== "number" || !Number.isFinite(modifiedAtMs) || modifiedAtMs <= 0) {
    return null;
  }
  const rel = formatRelativeTime(Math.floor(modifiedAtMs / 1000), Math.floor(nowMs / 1000));
  return rel || null;
}

export interface ReportAgeSummary {
  label: string;
  title: string;
}

/**
 * Summarizes the on-disk age of parsed (non-skipped) coverage artifacts for the
 * header strip. Returns `null` when no artifact was parsed so an empty scan
 * never displays a misleading age label.
 */
export function summarizeReportAge(
  artifacts: readonly CoverageArtifact[] | undefined,
  nowMs = Date.now(),
): ReportAgeSummary | null {
  if (!Array.isArray(artifacts)) return null;
  const parsed = artifacts.filter((artifact) => artifact && !artifact.skipped);
  if (parsed.length === 0) return null;

  const timestamps = parsed
    .map((artifact) => artifact.modified_at_ms)
    .filter((ms): ms is number => typeof ms === "number" && Number.isFinite(ms) && ms > 0);

  if (timestamps.length === 0) {
    return {
      label: "Report age unavailable",
      title: "Disk modification timestamps were not available for the parsed coverage reports.",
    };
  }

  const oldest = Math.min(...timestamps);
  const newest = Math.max(...timestamps);
  const newestAge = formatArtifactAge(newest, nowMs);
  const oldestAge = formatArtifactAge(oldest, nowMs);

  if (!newestAge || !oldestAge) {
    return {
      label: "Report age unavailable",
      title: "Disk modification timestamps were not available for the parsed coverage reports.",
    };
  }

  if (newestAge === oldestAge) {
    return {
      label: `Report ${newestAge}`,
      title: `Coverage report on disk last modified ${new Date(newest).toLocaleString()}`,
    };
  }

  return {
    label: `Reports ${newestAge} – ${oldestAge}`,
    title: `Newest report modified ${new Date(newest).toLocaleString()}; oldest report modified ${new Date(oldest).toLocaleString()}`,
  };
}
