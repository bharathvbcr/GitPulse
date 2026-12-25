// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ChangedFileCoverage, CoverageReport, DiffCoverageSummary, DiffCoverageVerdict, FileCoverageSummary } from "./types";

/** `changed` lists the uncommitted edits instead; see {@link filterChangedFiles}. */
export type CoverageFilter = "all" | "changed" | "missed" | "below80";
export type CoverageSort = "path" | "missed" | "coverage";
export interface MissedBlock { start: number; end: number }

export function filterCoverageFiles(files: readonly FileCoverageSummary[], query: string, language: string, filter: CoverageFilter, sort: CoverageSort): FileCoverageSummary[] {
  const needle = query.trim().toLowerCase();
  return files.filter(file => file.path.toLowerCase().includes(needle) && (!language || file.language === language)
    && (filter === "all" || filter === "changed" || (file.lines_found > 0 && (filter === "missed" ? file.lines_hit < file.lines_found : file.percentage < 80))))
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

/** The edited files matching the panel's filters. Ties keep the scanner's order: stale, partial, unmeasured, verified. */
export function filterChangedFiles(files: readonly ChangedFileCoverage[], query: string, language: string, sort: CoverageSort): ChangedFileCoverage[] {
  const needle = query.trim().toLowerCase();
  return files.filter(file => file.path.toLowerCase().includes(needle) && (!language || file.language === language))
    .sort((a, b) => {
      if (sort === "path") return a.path.localeCompare(b.path);
      const unmeasured = Number(a.changed_lines_found <= 0) - Number(b.changed_lines_found <= 0);
      if (unmeasured) return unmeasured;
      return sort === "missed"
        ? (b.changed_lines_found - b.changed_lines_hit) - (a.changed_lines_found - a.changed_lines_hit)
        : a.changed_percentage - b.changed_percentage;
    });
}

export const DIFF_VERDICTS: Record<DiffCoverageVerdict, { label: string; tone: "ok" | "warn" | "danger" | "neutral" }> = {
  verified: { label: "Covered", tone: "ok" },
  partial: { label: "Partial", tone: "warn" },
  stale: { label: "Stale", tone: "warn" },
  unmeasured: { label: "Unmeasured", tone: "neutral" },
};

/** What the report says about one edited file. A stale file never quotes counts for its new lines. */
export function changedFileDetail(file: ChangedFileCoverage): string {
  const lines = (count: number) => `${count} changed ${count === 1 ? "line" : "lines"}`;
  if (file.verdict === "stale") {
    const before = file.baseline ? ` Before the edit, ${file.baseline.lines_hit} of ${file.baseline.lines_found} lines were hit.` : "";
    return `${lines(file.changed_lines_total)}, edited after the coverage report was written.${before}`;
  }
  if (file.changed_lines_found <= 0) return `No report measured its ${lines(file.changed_lines_total)}.`;
  const unmeasured = file.changed_lines_total - file.changed_lines_found;
  return `${file.changed_lines_hit} of ${file.changed_lines_found} measured changed lines hit.${unmeasured > 0 ? ` ${unmeasured} more not instrumented.` : ""}`;
}

/** The header's one-line answer for every edited file, or null when there is none to give. */
export function changedLinesSummary(summary: DiffCoverageSummary | null | undefined): { text: string; tone: "ok" | "warn" | "neutral" } | null {
  if (!summary || summary.files.length === 0) return null;
  const parts: string[] = [];
  if (summary.changed_lines_found > 0) parts.push(`${summary.changed_lines_hit}/${summary.changed_lines_found} changed lines hit`);
  if (summary.stale_files > 0) parts.push(`${summary.stale_files} changed ${summary.stale_files === 1 ? "file" : "files"} stale`);
  if (summary.unmeasured_files > 0) parts.push(`${summary.unmeasured_files} unmeasured`);
  const tone = summary.stale_files > 0 || summary.partial_files > 0 ? "warn"
    : summary.unmeasured_files > 0 || summary.truncated ? "neutral" : "ok";
  return { text: parts.join(" · "), tone };
}

/** When the newest report that was read was written, or null when unknown. */
export function newestArtifactMs(report: CoverageReport | null): number | null {
  const times = (report?.artifacts ?? []).filter(artifact => !artifact.skipped)
    .map(artifact => artifact.modified_at_ms ?? Number.NaN).filter(ms => Number.isFinite(ms) && ms > 0);
  return times.length ? Math.max(...times) : null;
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
