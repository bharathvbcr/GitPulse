import type { CoverageReport, FileCoverageSummary } from "./types";

/** Overall before-and-after delta between a baseline report and the current report. */
export interface CoverageOverallDelta {
  previousPercentage: number;
  currentPercentage: number;
  /** Percentage-point delta rounded to one decimal place (e.g. +3.2, -1.4). */
  percentageDelta: number;
  linesHitDelta: number;
  linesFoundDelta: number;
  previousLinesFound: number;
  currentLinesFound: number;
  changed: boolean;
}

/** Per-file before-and-after delta between a baseline report and the current report. */
export interface FileCoverageDelta {
  path: string;
  previousPercentage: number | null;
  currentPercentage: number;
  /** Null when the file was newly added or previously unmeasured. */
  percentageDelta: number | null;
  linesHitDelta: number;
  linesFoundDelta: number;
  isNew: boolean;
  changed: boolean;
}

/** Complete overall + per-file delta summary for a repository. */
export interface CoverageDeltaSummary {
  overall: CoverageOverallDelta;
  /** Keyed by lowercased file path so lookups match the panel's case-folding. */
  files: Map<string, FileCoverageDelta>;
  changedFileCount: number;
  hasAnyChange: boolean;
}

function roundTenth(value: number): number {
  const rounded = Math.round(value * 10) / 10;
  return Object.is(rounded, -0) ? 0 : rounded;
}

function safeNumber(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

/** Formats a percentage-point delta with an explicit sign, e.g. `+3.2%`, `-1.0%`, `0.0%`. */
export function formatPercentDelta(delta: number): string {
  const rounded = roundTenth(safeNumber(delta));
  const prefix = rounded > 0 ? "+" : "";
  return `${prefix}${rounded.toFixed(1)}%`;
}

/** Formats a hit-line delta with an explicit sign, e.g. `+48 lines`, `-1 line`, `0 lines`. */
export function formatLinesDelta(delta: number): string {
  const count = Math.trunc(safeNumber(delta));
  const prefix = count > 0 ? "+" : "";
  const unit = Math.abs(count) === 1 ? "line" : "lines";
  return `${prefix}${count.toLocaleString()} ${unit}`;
}

/**
 * Computes overall and per-file coverage deltas between `baseline` and `current`.
 * Returns `null` when either report is missing.
 */
export function computeCoverageDelta(
  baseline: CoverageReport | null,
  current: CoverageReport | null,
): CoverageDeltaSummary | null {
  if (!baseline || !current) return null;

  const prevFound = safeNumber(baseline.overall?.lines_found);
  const currFound = safeNumber(current.overall?.lines_found);
  // Missing data is not measured 0%: never emit a misleading negative delta
  // when the current scan has no measured line records.
  if (currFound === 0) return null;

  const prevHit = safeNumber(baseline.overall?.lines_hit);
  const currHit = safeNumber(current.overall?.lines_hit);
  const prevPct = prevFound > 0 ? safeNumber(baseline.overall?.percentage) : 0;
  const currPct = safeNumber(current.overall?.percentage);
  const percentageDelta = prevFound > 0 ? roundTenth(currPct - prevPct) : 0;
  const linesHitDelta = currHit - prevHit;
  const linesFoundDelta = currFound - prevFound;
  const overallChanged = percentageDelta !== 0 || linesHitDelta !== 0 || linesFoundDelta !== 0;

  const baselineFiles = new Map<string, FileCoverageSummary>();
  for (const file of baseline.files ?? []) {
    baselineFiles.set(file.path.toLowerCase(), file);
  }

  const files = new Map<string, FileCoverageDelta>();
  let changedFileCount = 0;

  for (const file of current.files ?? []) {
    const key = file.path.toLowerCase();
    const prev = baselineFiles.get(key);
    const currFileFound = safeNumber(file.lines_found);
    const currFileHit = safeNumber(file.lines_hit);
    const currFilePct = currFileFound > 0 ? safeNumber(file.percentage) : 0;

    if (!prev) {
      const isNew = true;
      const changed = currFileFound > 0 || currFileHit > 0;
      if (changed) changedFileCount += 1;
      files.set(key, {
        path: file.path,
        previousPercentage: null,
        currentPercentage: currFilePct,
        percentageDelta: null,
        linesHitDelta: currFileHit,
        linesFoundDelta: currFileFound,
        isNew,
        changed,
      });
      continue;
    }

    const prevFileFound = safeNumber(prev.lines_found);
    const prevFileHit = safeNumber(prev.lines_hit);
    const prevFilePct = prevFileFound > 0 ? safeNumber(prev.percentage) : 0;
    const filePctDelta =
      prevFileFound > 0 && currFileFound > 0 ? roundTenth(currFilePct - prevFilePct) : null;
    const fileHitDelta = currFileHit - prevFileHit;
    const fileFoundDelta = currFileFound - prevFileFound;
    const changed =
      (filePctDelta !== null && filePctDelta !== 0) ||
      fileHitDelta !== 0 ||
      fileFoundDelta !== 0;

    if (changed) changedFileCount += 1;
    files.set(key, {
      path: file.path,
      previousPercentage: prevFileFound > 0 ? prevFilePct : null,
      currentPercentage: currFilePct,
      percentageDelta: filePctDelta,
      linesHitDelta: fileHitDelta,
      linesFoundDelta: fileFoundDelta,
      isNew: false,
      changed,
    });
  }

  return {
    overall: {
      previousPercentage: prevPct,
      currentPercentage: currPct,
      percentageDelta,
      linesHitDelta,
      linesFoundDelta,
      previousLinesFound: prevFound,
      currentLinesFound: currFound,
      changed: overallChanged,
    },
    files,
    changedFileCount,
    hasAnyChange: overallChanged || changedFileCount > 0,
  };
}

/** True when two coverage reports differ in overall totals or any file's measured coverage. */
export function reportsHaveDifferentCoverage(
  baseline: CoverageReport | null,
  current: CoverageReport | null,
): boolean {
  const delta = computeCoverageDelta(baseline, current);
  if (!delta) return false;
  if (delta.hasAnyChange) return true;
  return (baseline?.files.length ?? 0) !== (current?.files.length ?? 0);
}
