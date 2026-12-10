import { formatCoveragePercent } from "./format";
import type { CoverageReport, CoverageTotals, FileCoverageSummary } from "./types";

export interface CoverageMetricDelta {
  beforeMeasured: boolean;
  afterMeasured: boolean;
  beforePercentage: number;
  afterPercentage: number;
  percentageDelta: number;
  beforeLinesHit: number;
  afterLinesHit: number;
  linesHitDelta: number;
  beforeLinesFound: number;
  afterLinesFound: number;
  linesFoundDelta: number;
  unchanged: boolean;
}

export interface FocusedFileCoverageDelta extends CoverageMetricDelta {
  path: string;
}

export interface CoverageVerificationDelta {
  overall: CoverageMetricDelta;
  focusedFile: FocusedFileCoverageDelta | null;
  unchanged: boolean;
}

function safeCount(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return 0;
  return Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.trunc(value)));
}

function safePercentage(value: unknown, measured: boolean): number {
  if (!measured || typeof value !== "number" || !Number.isFinite(value) || value < 0) return 0;
  return Math.min(100, value);
}

/**
 * Computes the before-and-after coverage delta for a totals record (either
 * repository-wide overall totals or a single file's summary).
 */
export function computeMetricDelta(
  before: CoverageTotals | null | undefined,
  after: CoverageTotals | null | undefined,
): CoverageMetricDelta {
  const beforeLinesFound = safeCount(before?.lines_found);
  const afterLinesFound = safeCount(after?.lines_found);
  const beforeLinesHit = Math.min(safeCount(before?.lines_hit), beforeLinesFound);
  const afterLinesHit = Math.min(safeCount(after?.lines_hit), afterLinesFound);
  const beforeMeasured = beforeLinesFound > 0;
  const afterMeasured = afterLinesFound > 0;
  const beforePercentage = safePercentage(before?.percentage, beforeMeasured);
  const afterPercentage = safePercentage(after?.percentage, afterMeasured);
  const percentageDelta = afterPercentage - beforePercentage;
  const linesHitDelta = afterLinesHit - beforeLinesHit;
  const linesFoundDelta = afterLinesFound - beforeLinesFound;
  const unchanged =
    beforeMeasured === afterMeasured &&
    beforeLinesHit === afterLinesHit &&
    beforeLinesFound === afterLinesFound &&
    Math.abs(percentageDelta) < 0.005;

  return {
    beforeMeasured,
    afterMeasured,
    beforePercentage,
    afterPercentage,
    percentageDelta,
    beforeLinesHit,
    afterLinesHit,
    linesHitDelta,
    beforeLinesFound,
    afterLinesFound,
    linesFoundDelta,
    unchanged,
  };
}

function findFileCaseInsensitive(
  files: readonly FileCoverageSummary[] | undefined,
  path: string,
): FileCoverageSummary | undefined {
  if (!Array.isArray(files)) return undefined;
  const target = path.toLowerCase();
  return files.find((file) => file && typeof file.path === "string" && file.path.toLowerCase() === target);
}

/**
 * Computes overall and optional focused-file coverage deltas between a
 * pre-launch baseline snapshot and a newly applied `CoverageReport`.
 */
export function computeCoverageVerificationDelta(
  baseline: CoverageReport | null,
  current: CoverageReport,
  focusedPath?: string | null,
): CoverageVerificationDelta {
  const overall = computeMetricDelta(baseline?.overall, current?.overall);
  let focusedFile: FocusedFileCoverageDelta | null = null;

  if (focusedPath && focusedPath.trim()) {
    const beforeFile = findFileCaseInsensitive(baseline?.files, focusedPath);
    const afterFile = findFileCaseInsensitive(current?.files, focusedPath);
    if (beforeFile || afterFile) {
      focusedFile = {
        path: afterFile?.path ?? beforeFile?.path ?? focusedPath,
        ...computeMetricDelta(beforeFile, afterFile),
      };
    }
  }

  return {
    overall,
    focusedFile,
    unchanged: overall.unchanged && (focusedFile ? focusedFile.unchanged : true),
  };
}

/** Formats a signed percentage point delta such as `+3.2%`, `-1.5%`, or `0.0%`. */
export function formatSignedPercentDelta(delta: number): string {
  if (!Number.isFinite(delta) || Math.abs(delta) < 0.05) return "0.0%";
  const sign = delta > 0 ? "+" : "-";
  return `${sign}${Math.abs(delta).toFixed(1)}%`;
}

/** Formats a signed hit-line delta such as `+48 lines`, `+1 line`, or `-3 lines`. */
export function formatSignedLineDelta(delta: number): string {
  const safe = Number.isFinite(delta) ? Math.trunc(delta) : 0;
  const unit = Math.abs(safe) === 1 ? "line" : "lines";
  if (safe > 0) return `+${safe} ${unit}`;
  return `${safe} ${unit}`;
}

/** Concise inline delta summary such as `+3.2% (+48 lines)` or `unchanged`. */
export function formatDeltaCompact(metric: CoverageMetricDelta): string {
  if (metric.unchanged) return "unchanged";
  return `${formatSignedPercentDelta(metric.percentageDelta)} (${formatSignedLineDelta(metric.linesHitDelta)})`;
}

/** Concise before-and-after percentage summary such as `62.5% → 75.0%`. */
export function formatBeforeAfterRange(metric: CoverageMetricDelta): string {
  const before = metric.beforeMeasured ? formatCoveragePercent(metric.beforePercentage) : "Unmeasured";
  const after = metric.afterMeasured ? formatCoveragePercent(metric.afterPercentage) : "Unmeasured";
  if (before === after && metric.unchanged) return after;
  return `${before} → ${after}`;
}
