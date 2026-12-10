import type { CoverageGateEvaluation, CoverageReport, DiffFileCoverage, DiffLineRange, FileCoverageSummary } from "./types";

export type CoverageFilter = "all" | "missed" | "below80" | "failing_gate";
export type CoverageSort = "path" | "missed" | "coverage";
export type CoverageMetric = "lines" | "branches" | "functions";
export type CoverageViewMode = "flat" | "tree";
export type CoverageScope = "all" | "working_tree" | "branch";
export interface MissedBlock { start: number; end: number }

export interface CoverageMetricCounts {
  found: number;
  hit: number;
  missed: number;
  percentage: number | null;
}

export interface CoverageDirectorySummary {
  path: string;
  name: string;
  depth: number;
  fileCount: number;
  lines_found: number;
  lines_hit: number;
  percentage: number;
  branches_found: number;
  branches_hit: number;
  branch_percentage: number | null;
  functions_found: number;
  functions_hit: number;
  function_percentage: number | null;
}

export type CoverageTreeRow =
  | { kind: "dir"; key: string; depth: number; expanded: boolean; dir: CoverageDirectorySummary }
  | { kind: "file"; key: string; depth: number; file: FileCoverageSummary };

type MetricSource = Pick<
  FileCoverageSummary,
  | "lines_found"
  | "lines_hit"
  | "percentage"
  | "branches_found"
  | "branches_hit"
  | "branch_percentage"
  | "functions_found"
  | "functions_hit"
  | "function_percentage"
>;

function safeNonNegInt(value: number | undefined): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) return 0;
  return Math.trunc(value);
}

function roundedPercentage(found: number, hit: number): number | null {
  if (found <= 0) return null;
  const clamped = Math.min(hit, found);
  return Math.round((clamped / found) * 1000) / 10;
}

/**
 * Extracts found/hit/missed/percentage for the active metric, returning
 * `percentage: null` when a file or folder has no measured items for that
 * metric so line-only formats never show false 0.0% values.
 */
export function metricCounts(item: MetricSource, metric: CoverageMetric): CoverageMetricCounts {
  if (metric === "branches") {
    const found = safeNonNegInt(item.branches_found);
    const hit = Math.min(safeNonNegInt(item.branches_hit), found);
    const pct =
      found > 0
        ? typeof item.branch_percentage === "number" && Number.isFinite(item.branch_percentage)
          ? item.branch_percentage
          : roundedPercentage(found, hit)
        : null;
    return { found, hit, missed: Math.max(0, found - hit), percentage: pct };
  }
  if (metric === "functions") {
    const found = safeNonNegInt(item.functions_found);
    const hit = Math.min(safeNonNegInt(item.functions_hit), found);
    const pct =
      found > 0
        ? typeof item.function_percentage === "number" && Number.isFinite(item.function_percentage)
          ? item.function_percentage
          : roundedPercentage(found, hit)
        : null;
    return { found, hit, missed: Math.max(0, found - hit), percentage: pct };
  }
  const found = safeNonNegInt(item.lines_found);
  const hit = Math.min(safeNonNegInt(item.lines_hit), found);
  const pct =
    found > 0
      ? Number.isFinite(item.percentage)
        ? item.percentage
        : roundedPercentage(found, hit)
      : null;
  return { found, hit, missed: Math.max(0, found - hit), percentage: pct };
}

function compareByMetric(
  aPath: string,
  aItem: MetricSource,
  bPath: string,
  bItem: MetricSource,
  sort: CoverageSort,
  metric: CoverageMetric,
): number {
  if (sort !== "path") {
    const aCounts = metricCounts(aItem, metric);
    const bCounts = metricCounts(bItem, metric);
    const unmeasured = Number(aCounts.found <= 0) - Number(bCounts.found <= 0);
    if (unmeasured) return unmeasured;
    const delta =
      sort === "missed"
        ? bCounts.missed - aCounts.missed
        : (aCounts.percentage ?? 0) - (bCounts.percentage ?? 0);
    if (delta) return delta;
  }
  return aPath.localeCompare(bPath);
}

export function filterCoverageFiles(
  files: readonly FileCoverageSummary[],
  query: string,
  language: string,
  filter: CoverageFilter,
  sort: CoverageSort,
  gateEvaluation?: CoverageGateEvaluation | null,
  fallbackThreshold = 80,
  metric: CoverageMetric = "lines",
): FileCoverageSummary[] {
  const needle = query.trim().toLowerCase();
  const gateByPath =
    filter === "failing_gate" && gateEvaluation && gateEvaluation.files.length > 0
      ? new Map(gateEvaluation.files.map((entry) => [entry.path, entry]))
      : null;
  const threshold = Number.isFinite(fallbackThreshold) ? Math.min(100, Math.max(0, fallbackThreshold)) : 80;
  return files
    .filter((file) => {
      if (!file.path.toLowerCase().includes(needle)) return false;
      if (language && file.language !== language) return false;
      if (filter === "all") return true;
      if (filter === "failing_gate") {
        // Coverage gates are line-coverage thresholds, whichever metric is displayed.
        if (file.lines_found <= 0) return false;
        if (gateByPath) {
          const fileGate = gateByPath.get(file.path);
          return fileGate ? !fileGate.passed : false;
        }
        return file.percentage + 1e-9 < threshold;
      }
      const counts = metricCounts(file, metric);
      if (counts.found <= 0) return false;
      return filter === "missed" ? counts.hit < counts.found : (counts.percentage ?? 0) < 80;
    })
    .sort((a, b) => compareByMetric(a.path, a, b.path, b, sort, metric));
}

interface MutableDirNode {
  path: string;
  name: string;
  depth: number;
  fileCount: number;
  lines_found: number;
  lines_hit: number;
  branches_found: number;
  branches_hit: number;
  functions_found: number;
  functions_hit: number;
  childDirs: MutableDirNode[];
  childFiles: FileCoverageSummary[];
}

function finalizeDirSummary(node: MutableDirNode): CoverageDirectorySummary {
  const linePct = roundedPercentage(node.lines_found, node.lines_hit) ?? 0;
  return {
    path: node.path,
    name: node.name,
    depth: node.depth,
    fileCount: node.fileCount,
    lines_found: node.lines_found,
    lines_hit: node.lines_hit,
    percentage: linePct,
    branches_found: node.branches_found,
    branches_hit: node.branches_hit,
    branch_percentage: roundedPercentage(node.branches_found, node.branches_hit),
    functions_found: node.functions_found,
    functions_hit: node.functions_hit,
    function_percentage: roundedPercentage(node.functions_found, node.functions_hit),
  };
}

function buildDirectoryTreeNodes(files: readonly FileCoverageSummary[]): {
  dirMap: Map<string, MutableDirNode>;
  rootDirs: MutableDirNode[];
  rootFiles: FileCoverageSummary[];
} {
  const dirMap = new Map<string, MutableDirNode>();
  const rootDirs: MutableDirNode[] = [];
  const rootFiles: FileCoverageSummary[] = [];

  for (const file of files) {
    const normalized = file.path.replace(/\\/g, "/");
    const lastSlash = normalized.lastIndexOf("/");
    if (lastSlash <= 0) {
      rootFiles.push(file);
      continue;
    }

    const linesFound = safeNonNegInt(file.lines_found);
    const linesHit = Math.min(safeNonNegInt(file.lines_hit), linesFound);
    const branchesFound = safeNonNegInt(file.branches_found);
    const branchesHit = Math.min(safeNonNegInt(file.branches_hit), branchesFound);
    const functionsFound = safeNonNegInt(file.functions_found);
    const functionsHit = Math.min(safeNonNegInt(file.functions_hit), functionsFound);

    const dirPart = normalized.slice(0, lastSlash);
    const segments = dirPart.split("/");
    let prefix = "";
    let parent: MutableDirNode | null = null;

    for (let depth = 0; depth < segments.length; depth += 1) {
      const segment = segments[depth];
      if (!segment) continue;
      prefix = prefix ? `${prefix}/${segment}` : segment;
      let node = dirMap.get(prefix);
      if (!node) {
        node = {
          path: prefix,
          name: segment,
          depth: parent ? parent.depth + 1 : 0,
          fileCount: 0,
          lines_found: 0,
          lines_hit: 0,
          branches_found: 0,
          branches_hit: 0,
          functions_found: 0,
          functions_hit: 0,
          childDirs: [],
          childFiles: [],
        };
        dirMap.set(prefix, node);
        if (parent) parent.childDirs.push(node);
        else rootDirs.push(node);
      }
      node.fileCount += 1;
      node.lines_found += linesFound;
      node.lines_hit += linesHit;
      node.branches_found += branchesFound;
      node.branches_hit += branchesHit;
      node.functions_found += functionsFound;
      node.functions_hit += functionsHit;
      parent = node;
    }

    if (parent) parent.childFiles.push(file);
    else rootFiles.push(file);
  }

  return { dirMap, rootDirs, rootFiles };
}

/**
 * Aggregates line, branch, and function totals for every folder prefix in
 * `files` and returns them sorted by the requested sort and metric.
 */
export function summarizeCoverageDirectories(
  files: readonly FileCoverageSummary[],
  sort: CoverageSort = "coverage",
  metric: CoverageMetric = "lines",
): CoverageDirectorySummary[] {
  const { dirMap } = buildDirectoryTreeNodes(files);
  const summaries: CoverageDirectorySummary[] = [];
  for (const node of dirMap.values()) {
    summaries.push(finalizeDirSummary(node));
  }
  summaries.sort((a, b) => compareByMetric(a.path, a, b.path, b, sort, metric));
  return summaries;
}

/**
 * Builds and flattens visible directory and file rows synchronously for the
 * virtualized sidebar. Directories sort alongside sibling directories and
 * files alongside sibling files using the active sort and metric.
 */
export function flattenCoverageTree(
  files: readonly FileCoverageSummary[],
  sort: CoverageSort,
  metric: CoverageMetric,
  expandedDirs: ReadonlySet<string>,
  expandAll = false,
): CoverageTreeRow[] {
  const { rootDirs, rootFiles } = buildDirectoryTreeNodes(files);
  const rows: CoverageTreeRow[] = [];

  const emitLevel = (
    dirs: MutableDirNode[],
    levelFiles: FileCoverageSummary[],
    fileDepth: number,
  ) => {
    const finalizedDirs = dirs.map((node) => ({ node, summary: finalizeDirSummary(node) }));
    finalizedDirs.sort((a, b) =>
      compareByMetric(a.summary.path, a.summary, b.summary.path, b.summary, sort, metric),
    );
    for (const { node, summary } of finalizedDirs) {
      const expanded = expandAll || expandedDirs.has(summary.path);
      rows.push({
        kind: "dir",
        key: `dir:${summary.path}`,
        depth: summary.depth,
        expanded,
        dir: summary,
      });
      if (expanded) {
        emitLevel(node.childDirs, node.childFiles, summary.depth + 1);
      }
    }

    const sortedFiles = [...levelFiles].sort((a, b) =>
      compareByMetric(a.path, a, b.path, b, sort, metric),
    );
    for (const file of sortedFiles) {
      rows.push({
        kind: "file",
        key: `file:${file.path}`,
        depth: fileDepth,
        file,
      });
    }
  };

  emitLevel(rootDirs, rootFiles, 0);
  return rows;
}

/** Filters and sorts diff-changed files, preserving uninstrumented rows when reviewing coverage gaps. */
export function filterDiffCoverageFiles(
  files: readonly DiffFileCoverage[],
  query: string,
  language: string,
  filter: CoverageFilter,
  sort: CoverageSort,
  gateEvaluation?: CoverageGateEvaluation | null,
  fallbackThreshold = 80,
): DiffFileCoverage[] {
  const needle = query.trim().toLowerCase();
  const gateByPath =
    filter === "failing_gate" && gateEvaluation && gateEvaluation.files.length > 0
      ? new Map(gateEvaluation.files.map((entry) => [entry.path, entry]))
      : null;
  const threshold = Number.isFinite(fallbackThreshold) ? Math.min(100, Math.max(0, fallbackThreshold)) : 80;
  return files
    .filter((file) => {
      if (needle && !file.path.toLowerCase().includes(needle)) return false;
      if (language && file.language !== language) return false;
      if (filter === "all") return true;
      if (filter === "failing_gate") {
        // Gates judge the whole file; a changed file is listed when its file gate fails.
        if (gateByPath) {
          const fileGate = gateByPath.get(file.path);
          return fileGate ? !fileGate.passed : false;
        }
        return file.instrumented && file.changed_lines_found > 0 && file.percentage + 1e-9 < threshold;
      }
      if (!file.instrumented) return true;
      if (file.changed_lines_found <= 0) return false;
      return filter === "missed"
        ? file.changed_lines_hit < file.changed_lines_found
        : file.percentage < 80;
    })
    .sort((a, b) => {
      if (sort === "missed") {
        const aMissed = Math.max(0, a.changed_lines_found - a.changed_lines_hit);
        const bMissed = Math.max(0, b.changed_lines_found - b.changed_lines_hit);
        if (bMissed !== aMissed) return bMissed - aMissed;
        const uninst = Number(a.instrumented) - Number(b.instrumented);
        if (uninst !== 0) return uninst;
        if (b.changed_lines_total !== a.changed_lines_total) {
          return b.changed_lines_total - a.changed_lines_total;
        }
      } else if (sort === "coverage") {
        const uninst = Number(a.instrumented) - Number(b.instrumented);
        if (uninst !== 0) return uninst;
        const unmeasured = Number(a.changed_lines_found <= 0) - Number(b.changed_lines_found <= 0);
        if (unmeasured !== 0) return unmeasured;
        if (a.percentage !== b.percentage) return a.percentage - b.percentage;
      }
      return a.path.localeCompare(b.path);
    });
}

/** True when 1-based `lineNo` falls inside any sorted inclusive `DiffLineRange`. */
export function isLineInRanges(lineNo: number, ranges: readonly DiffLineRange[] | undefined): boolean {
  if (!ranges || ranges.length === 0) return false;
  let lo = 0;
  let hi = ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const r = ranges[mid];
    if (lineNo < r.start) hi = mid - 1;
    else if (lineNo > r.end) lo = mid + 1;
    else return true;
  }
  return false;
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
function sumPositiveArtifactCount(
  artifacts: readonly CoverageReport["artifacts"][number][],
  pick: (artifact: CoverageReport["artifacts"][number]) => number | undefined,
): number {
  return artifacts.reduce((sum, artifact) => {
    const n = pick(artifact);
    return typeof n === "number" && Number.isFinite(n) && n > 0 ? sum + n : sum;
  }, 0);
}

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
  const stale = sumPositiveArtifactCount(report.artifacts, a => a.stale_files);
  if (stale > 0) reasons.push(`${stale} stale ${stale === 1 ? "file was" : "files were"} excluded from totals`);
  const unresolved = sumPositiveArtifactCount(report.artifacts, a => a.unresolved_files);
  if (unresolved > 0) reasons.push(`${unresolved} reported ${unresolved === 1 ? "file" : "files"} matched no file in this repository`);
  const pastEof = sumPositiveArtifactCount(report.artifacts, a => a.lines_past_eof);
  if (pastEof > 0) reasons.push(`${pastEof} ${pastEof === 1 ? "line" : "lines"} past end of file ${pastEof === 1 ? "was" : "were"} dropped`);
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
