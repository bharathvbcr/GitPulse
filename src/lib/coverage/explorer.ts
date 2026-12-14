import type { ChangedFileCoverage, CoverageReport, DiffCoverageSummary, DiffCoverageVerdict, FileCoverageSummary } from "./types";

export type CoverageFilter = "all" | "missed" | "below80" | "agent_edits";
export type CoverageSort = "path" | "missed" | "coverage";
export interface MissedBlock { start: number; end: number }

export function filterCoverageFiles(files: readonly FileCoverageSummary[], query: string, language: string, filter: CoverageFilter, sort: CoverageSort): FileCoverageSummary[] {
  const needle = query.trim().toLowerCase();
  return files.filter(file => file.path.toLowerCase().includes(needle) && (!language || file.language === language)
    && (filter === "all" || filter === "agent_edits" || (file.lines_found > 0 && (filter === "missed" ? file.lines_hit < file.lines_found : file.percentage < 80))))
    .sort((a, b) => {
      if (sort !== "path") {
        const unmeasured = Number(a.lines_found <= 0) - Number(b.lines_found <= 0);
        if (unmeasured) return unmeasured;
        const delta = sort === "missed" ? (b.lines_found - b.lines_hit) - (a.lines_found - a.lines_hit) : a.percentage - b.percentage;
        if (delta) return delta;
      }
      return a.path.localeCompare(b.path);
    });
}

const VERDICT_RANK: Record<DiffCoverageVerdict, number> = {
  stale: 0,
  partial: 1,
  unmeasured: 2,
  verified: 3,
};

export function filterChangedCoverageFiles(
  files: readonly ChangedFileCoverage[],
  query: string,
  language: string,
  sort: CoverageSort,
): ChangedFileCoverage[] {
  const needle = query.trim().toLowerCase();
  return files
    .filter((file) => file.path.toLowerCase().includes(needle) && (!language || file.language === language))
    .sort((a, b) => {
      if (sort === "path") return a.path.localeCompare(b.path);
      const rankDelta = VERDICT_RANK[a.verdict] - VERDICT_RANK[b.verdict];
      if (rankDelta) return rankDelta;
      if (sort === "missed") {
        const missedDelta =
          (b.changed_lines_found - b.changed_lines_hit) -
          (a.changed_lines_found - a.changed_lines_hit);
        if (missedDelta) return missedDelta;
      } else {
        const pctDelta = a.changed_percentage - b.changed_percentage;
        if (pctDelta) return pctDelta;
      }
      return a.path.localeCompare(b.path);
    });
}

/** Most recent `modified_at_ms` across non-skipped artifacts, or null when unavailable. */
export function latestArtifactModifiedAtMs(report: CoverageReport | null): number | null {
  if (!report) return null;
  let latest: number | null = null;
  for (const artifact of report.artifacts) {
    if (artifact.skipped) continue;
    const ts = artifact.modified_at_ms;
    if (typeof ts === "number" && Number.isFinite(ts) && ts > 0) {
      if (latest === null || ts > latest) latest = ts;
    }
  }
  return latest;
}

/** Formats an artifact timestamp as a compact local time/date string. */
export function formatArtifactTimestamp(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "Artifact age unknown";
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return sameDay
    ? date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })
    : date.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

export function diffVerdictLabel(verdict: DiffCoverageVerdict): string {
  switch (verdict) {
    case "verified":
      return "Verified";
    case "partial":
      return "Partial";
    case "stale":
      return "Stale";
    case "unmeasured":
      return "Unmeasured";
  }
}

export function diffVerdictTone(verdict: DiffCoverageVerdict): "ok" | "warn" | "danger" | "neutral" {
  switch (verdict) {
    case "verified":
      return "ok";
    case "partial":
      return "warn";
    case "stale":
      return "danger";
    case "unmeasured":
      return "neutral";
  }
}

/** Concise live verification status for the active repository's changed lines. */
export function diffCoverageStatusSummary(summary: DiffCoverageSummary | null | undefined): string {
  if (!summary || summary.files.length === 0) {
    return "No uncommitted edits to verify. Watching coverage artifacts for live updates.";
  }
  if (summary.stale_files > 0) {
    const noun = summary.stale_files === 1 ? "edited file has" : "edited files have";
    return `${summary.stale_files} ${noun} stale coverage — updates automatically when a new report is written.`;
  }
  if (summary.partial_files > 0) {
    const noun = summary.partial_files === 1 ? "file needs" : "files need";
    return `Partial: ${summary.changed_lines_hit} of ${summary.changed_lines_found} edited lines hit (${summary.partial_files} ${noun} tests).`;
  }
  if (summary.verified_files > 0 && summary.unmeasured_files === 0) {
    return `Verified: ${summary.changed_lines_hit} of ${summary.changed_lines_found} edited lines hit.`;
  }
  if (summary.verified_files > 0) {
    return `${summary.changed_lines_hit} of ${summary.changed_lines_found} edited lines hit · ${summary.unmeasured_files} unmeasured.`;
  }
  const noun = summary.unmeasured_files === 1 ? "edited file is" : "edited files are";
  return `${summary.unmeasured_files} ${noun} unmeasured — watching coverage artifacts for live updates.`;
}

/** Unknown/uninstrumented lines never become misses; navigation stays inside loaded source. */
export function missedLineBlocks(hits: ReadonlyMap<number, number>, sourceLength: number): MissedBlock[] {
  const lines = [...hits].filter(([line, count]) => count === 0 && Number.isInteger(line) && line > 0 && line <= sourceLength)
    .map(([line]) => line).sort((a, b) => a - b);
  const blocks: MissedBlock[] = [];
  for (const line of lines) {
    const last = blocks.at(-1);
    if (last && line === last.end + 1) last.end = line;
    else blocks.push({ start: line, end: line });
  }
  return blocks;
}

export function moveMissedBlock(blocks: readonly MissedBlock[], current: number | null, direction: 1 | -1): number | null {
  if (!blocks.length) return null;
  const index = blocks.findIndex(block => block.start === current);
  if (index < 0) return (direction === 1 ? blocks[0] : blocks[blocks.length - 1]).start;
  return blocks[(index + direction + blocks.length) % blocks.length].start;
}

/**
 * Every reason this scan covers less than the repository, in the reader's words.
 *
 * "Partial coverage" on its own names none of the six conditions that produce
 * it, so a header showing it could not answer the only question it raises. The
 * status below is now derived from this list rather than from a second copy of
 * the same predicates, which also fixes an over-report: a limit notice that
 * dropped nothing (`kept === total`) used to count as partial while the chip it
 * fed printed no detail, so the word had no recoverable cause at all.
 */
export function coverageScanReasons(report: CoverageReport | null, excluded: boolean): string[] {
  if (!report) return [];
  const reasons: string[] = [];
  if (report.truncated) reasons.push("the scan did not read every artifact");
  for (const notice of report.limit_notices ?? []) {
    if (notice && notice.total > notice.kept) reasons.push(`only ${notice.kept} of ${notice.total} ${notice.resource} were kept`);
  }
  if (report.go_modules_partial) reasons.push("the Go module search was cut short");
  const skipped = report.artifacts.filter(a => a.skipped).length;
  if (skipped > 0) reasons.push(`${skipped} coverage ${skipped === 1 ? "artifact was" : "artifacts were"} skipped`);
  // Only a real positive count adds: a missing, null, NaN or negative value
  // from a malformed report must neither cancel nor hide another artifact's.
  const unresolved = report.artifacts.reduce((sum, a) => {
    const n = a.unresolved_files;
    return typeof n === "number" && Number.isFinite(n) && n > 0 ? sum + n : sum;
  }, 0);
  if (unresolved > 0) reasons.push(`${unresolved} reported ${unresolved === 1 ? "file" : "files"} matched no file in this repository`);
  const missing = report.families.filter(f => !f.found);
  if (missing.length > 0) reasons.push(`no report found for ${missing.map(f => f.family).join(", ")}`);
  if (excluded) reasons.push("a command only passed with files excluded from measurement");
  return reasons;
}

export function coverageScanStatus(report: CoverageReport | null, scanning: boolean, failed: boolean, excluded: boolean): string {
  if (scanning) return "Scanning…";
  if (failed) return report ? "Stale · scan failed" : "Scan failed";
  if (!report) return "Not scanned";
  if (report.overall.lines_found <= 0) return report.truncated ? "Unmeasured · partial scan" : "Unmeasured";
  return coverageScanReasons(report, excluded).length > 0 ? "Partial coverage" : "Measured";
}
