import { formatRelativeTime } from "../format";
import type { CoverageArtifact } from "./types";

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

/**
 * Returns the oldest valid filesystem modification timestamp (epoch ms) among
 * non-skipped artifacts, or `null` when no non-skipped artifact has a valid
 * timestamp. Using the oldest active report avoids hiding a stale artifact
 * behind a freshly generated sibling in polyglot repositories.
 */
export function oldestArtifactModifiedAtMs(
  artifacts: readonly CoverageArtifact[] | undefined,
): number | null {
  if (!Array.isArray(artifacts)) return null;
  let oldest: number | null = null;
  for (const artifact of artifacts) {
    if (!artifact || artifact.skipped) continue;
    const ms = artifact.modified_at_ms;
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms <= 0) continue;
    if (oldest === null || ms < oldest) oldest = ms;
  }
  return oldest;
}

/**
 * Formats the header age label and tooltip for active coverage artifacts.
 * Falls back to `"Artifact age unknown"` only when no non-skipped artifact
 * carries a valid filesystem modification timestamp.
 */
export function formatArtifactAge(
  artifacts: readonly CoverageArtifact[] | undefined,
  nowMs?: number,
): { label: string; title: string } {
  const oldestMs = oldestArtifactModifiedAtMs(artifacts);
  if (oldestMs === null) {
    return {
      label: "Artifact age unknown",
      title:
        "No disk modification timestamp was available for the coverage artifacts on disk, so the scanner cannot say how old the report is.",
    };
  }
  const timestampSec = Math.floor(oldestMs / 1000);
  const nowSec = Math.floor((nowMs ?? Date.now()) / 1000);
  const relative = formatRelativeTime(timestampSec, nowSec);
  if (!relative) {
    return {
      label: "Artifact age unknown",
      title:
        "No disk modification timestamp was available for the coverage artifacts on disk, so the scanner cannot say how old the report is.",
    };
  }
  return {
    label: `Report updated ${relative}`,
    title: `Oldest coverage artifact modified ${new Date(oldestMs).toLocaleString()} (disk modification time; test outcomes are not recorded).`,
  };
}

/**
 * Shared dropped-count labels for one coverage artifact, used by both the
 * plain-text report export and the sidebar artifact list so the two surfaces
 * never drift.
 */
export function formatArtifactDroppedCounts(artifact: CoverageArtifact): string[] {
  const entries: ReadonlyArray<[unknown, string, string]> = [
    [artifact.stale_files, "stale file", "stale files"],
    [artifact.unresolved_files, "unresolved file", "unresolved files"],
    [artifact.lines_past_eof, "line past end of file", "lines past end of file"],
  ];
  return entries
    .filter(([count]) => typeof count === "number" && Number.isFinite(count) && count > 0)
    .map(([count, singular, plural]) => `${count} ${count === 1 ? singular : plural}`);
}
