import type { CoverageReport, FileCoverageSummary } from "./types";
import type { FileStatus } from "../repos/storeTypes";
import { isUntrackedStatusCode } from "../files/fileStatus";
import {
  getLanguageBrandColor,
  getLanguageDisplayName,
  resolveLanguageIconKey,
} from "../language/languageLogos";

export type CoverageFilter = "all" | "missed" | "below80" | "changed";
export type CoverageSort = "path" | "missed" | "coverage";
export type GitCoverageBadge = "M" | "A" | "?";
export interface MissedBlock { start: number; end: number }

export interface CoverageFileEntry extends FileCoverageSummary {
  /** Compact Git working-tree badge when the file matches $repoStore.statuses. */
  gitBadge?: GitCoverageBadge;
  /** True when synthesized from $repoStore.statuses because no coverage artifact reported this file. */
  unmeasuredWorkingTree?: boolean;
}

const BINARY_ARTIFACT_EXTENSIONS = new Set([
  // Images
  "png", "jpg", "jpeg", "gif", "webp", "ico", "avif", "bmp", "tif", "tiff", "icns", "psd", "heic",
  // Archives
  "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "zst",
  // Compiled binaries, objects, bytecode & coverage binary artifacts
  "exe", "dll", "so", "dylib", "a", "o", "obj", "lib", "wasm", "pyc", "pyo", "class",
  "jar", "war", "ear", "profraw", "profdata", "gcda", "gcno", "pdb", "bin", "dat",
  // Databases & binary lockfiles
  "db", "sqlite", "sqlite3", "lockb",
  // Fonts, media & office documents
  "woff", "woff2", "ttf", "otf", "eot",
  "mp3", "mp4", "mov", "avi", "mkv", "wav", "flac", "ogg", "webm",
  "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
]);

const BINARY_ARTIFACT_FILENAMES = new Set([".ds_store", ".coverage"]);

/** Normalizes repository-relative paths across slash styles and leading `./` prefixes. */
export function normalizeCoveragePath(path: string): string {
  return path.replaceAll("\\", "/").replace(/^(?:\.\/)+/, "");
}

function normalizedKey(path: string): string {
  return normalizeCoveragePath(path).toLowerCase();
}

/** True when a porcelain status code marks a file as deleted in the index or working tree. */
export function isDeletedStatusCode(code: string): boolean {
  return code.replaceAll(" ", "").toUpperCase().includes("D");
}

/**
 * Maps a working-tree FileStatus to the compact Coverage sidebar badge (`M`, `A`, `?`).
 * Returns `null` for deleted entries so removed files never appear as unmeasured rows.
 */
export function gitStatusBadge(status: Pick<FileStatus, "status_code">): GitCoverageBadge | null {
  if (isDeletedStatusCode(status.status_code)) return null;
  if (isUntrackedStatusCode(status.status_code)) return "?";
  const compact = status.status_code.replaceAll(" ", "").toUpperCase();
  if (compact.includes("A")) return "A";
  return "M";
}

/**
 * True for non-source binary artifacts that should not be synthesized as unmeasured
 * rows in the Coverage sidebar.
 */
export function isBinaryArtifactPath(path: string): boolean {
  const normalized = normalizeCoveragePath(path).toLowerCase();
  const filename = normalized.slice(normalized.lastIndexOf("/") + 1);
  if (!filename) return true;
  if (BINARY_ARTIFACT_FILENAMES.has(filename)) return true;
  const dotIdx = filename.lastIndexOf(".");
  if (dotIdx <= 0 || dotIdx === filename.length - 1) return false;
  return BINARY_ARTIFACT_EXTENSIONS.has(filename.slice(dotIdx + 1));
}

/**
 * Builds a normalized (lowercase, forward-slash) set of non-deleted working-tree paths
 * from `$repoStore.statuses` for `filterCoverageFiles(..., "changed", ...)`.
 */
export function buildChangedPathSet(statuses: readonly Pick<FileStatus, "path" | "status_code">[]): Set<string> {
  const paths = new Set<string>();
  for (const status of statuses) {
    if (!status.path || gitStatusBadge(status) === null) continue;
    paths.add(normalizedKey(status.path));
  }
  return paths;
}

/**
 * Merges working-tree Git statuses with artifact-reported coverage files without
 * mutating `report.files` or affecting `report.overall` / language totals.
 *
 * - Artifact-reported files matching a non-deleted status receive their `gitBadge`.
 * - Non-deleted, non-binary working-tree files absent from artifacts are appended
 *   as synthetic unmeasured rows (`lines_found: 0`, `unmeasuredWorkingTree: true`).
 */
export function mergeWorkingTreeCoverageFiles(
  reportedFiles: readonly FileCoverageSummary[],
  statuses: readonly Pick<FileStatus, "path" | "status_code">[],
): CoverageFileEntry[] {
  const statusByKey = new Map<string, { path: string; badge: GitCoverageBadge }>();
  for (const status of statuses) {
    if (!status.path) continue;
    const badge = gitStatusBadge(status);
    if (!badge) continue;
    const normPath = normalizeCoveragePath(status.path);
    const key = normPath.toLowerCase();
    const existing = statusByKey.get(key);
    if (!existing) {
      statusByKey.set(key, { path: normPath, badge });
    } else if (existing.badge === "?" && badge !== "?") {
      statusByKey.set(key, { path: normPath, badge });
    }
  }

  const seenKeys = new Set<string>();
  const merged: CoverageFileEntry[] = reportedFiles.map((file) => {
    const key = normalizedKey(file.path);
    seenKeys.add(key);
    const match = statusByKey.get(key);
    return match ? { ...file, gitBadge: match.badge } : { ...file };
  });

  for (const [key, entry] of statusByKey) {
    if (seenKeys.has(key) || isBinaryArtifactPath(entry.path)) continue;
    seenKeys.add(key);
    const iconKey = resolveLanguageIconKey(entry.path);
    merged.push({
      path: entry.path,
      language: iconKey === "file" ? "Other" : getLanguageDisplayName(iconKey),
      color_hex: getLanguageBrandColor(iconKey),
      lines_found: 0,
      lines_hit: 0,
      percentage: 0,
      gitBadge: entry.badge,
      unmeasuredWorkingTree: true,
    });
  }

  return merged;
}

export function filterCoverageFiles<T extends FileCoverageSummary>(
  files: readonly T[],
  query: string,
  language: string,
  filter: CoverageFilter,
  sort: CoverageSort,
  changedPaths?: ReadonlySet<string>,
): T[] {
  const needle = query.trim().toLowerCase();
  return files.filter((file) => {
    if (!file.path.toLowerCase().includes(needle)) return false;
    if (language && file.language !== language) return false;
    if (filter === "all") return true;
    if (filter === "changed") {
      if (!changedPaths || changedPaths.size === 0) return false;
      const norm = normalizeCoveragePath(file.path);
      return changedPaths.has(norm) || changedPaths.has(norm.toLowerCase());
    }
    return file.lines_found > 0 && (filter === "missed" ? file.lines_hit < file.lines_found : file.percentage < 80);
  }).sort((a, b) => {
    if (sort !== "path") {
      const unmeasured = Number(a.lines_found <= 0) - Number(b.lines_found <= 0);
      if (unmeasured) return unmeasured;
      const delta = sort === "missed" ? (b.lines_found - b.lines_hit) - (a.lines_found - a.lines_hit) : a.percentage - b.percentage;
      if (delta) return delta;
    }
    return a.path.localeCompare(b.path);
  });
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
