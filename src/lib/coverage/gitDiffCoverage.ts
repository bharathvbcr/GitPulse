import type { AnnotatedDiffLine } from "../diff/wordDiff";
import type { FileStatus } from "../repos/storeTypes";
import type { FileCoverageSummary } from "./types";

export type GitStatusBadge = "M" | "A" | "?";

export interface CoverageFileRow extends FileCoverageSummary {
  /** Compact working-tree Git status badge when this file has local edits. */
  gitStatus?: GitStatusBadge;
  /** True when synthesized from working-tree Git status and absent from coverage artifacts. */
  unmeasured?: boolean;
}

export interface LineBlock {
  start: number;
  end: number;
}

export interface SourceLanguageInfo {
  language: string;
  color_hex: string;
}

const SOURCE_EXTENSIONS: Readonly<Record<string, SourceLanguageInfo>> = {
  ts: { language: "TypeScript", color_hex: "#3178c6" },
  tsx: { language: "TypeScript", color_hex: "#3178c6" },
  mts: { language: "TypeScript", color_hex: "#3178c6" },
  cts: { language: "TypeScript", color_hex: "#3178c6" },
  js: { language: "JavaScript", color_hex: "#f1e05a" },
  jsx: { language: "JavaScript", color_hex: "#f1e05a" },
  mjs: { language: "JavaScript", color_hex: "#f1e05a" },
  cjs: { language: "JavaScript", color_hex: "#f1e05a" },
  svelte: { language: "Svelte", color_hex: "#ff3e00" },
  vue: { language: "Vue", color_hex: "#41b883" },
  rs: { language: "Rust", color_hex: "#dea584" },
  py: { language: "Python", color_hex: "#3572A5" },
  pyw: { language: "Python", color_hex: "#3572A5" },
  go: { language: "Go", color_hex: "#00ADD8" },
  java: { language: "Java", color_hex: "#b07219" },
  kt: { language: "Kotlin", color_hex: "#A97BFF" },
  kts: { language: "Kotlin", color_hex: "#A97BFF" },
  scala: { language: "Scala", color_hex: "#c22d40" },
  c: { language: "C", color_hex: "#555555" },
  h: { language: "C", color_hex: "#555555" },
  cpp: { language: "C++", color_hex: "#f34b7d" },
  cc: { language: "C++", color_hex: "#f34b7d" },
  cxx: { language: "C++", color_hex: "#f34b7d" },
  hpp: { language: "C++", color_hex: "#f34b7d" },
  hxx: { language: "C++", color_hex: "#f34b7d" },
  cs: { language: "C#", color_hex: "#178600" },
  rb: { language: "Ruby", color_hex: "#701516" },
  php: { language: "PHP", color_hex: "#4F5D95" },
  swift: { language: "Swift", color_hex: "#F05138" },
  dart: { language: "Dart", color_hex: "#00B4AB" },
  ex: { language: "Elixir", color_hex: "#6e4a7e" },
  exs: { language: "Elixir", color_hex: "#6e4a7e" },
  zig: { language: "Zig", color_hex: "#ec915c" },
  sh: { language: "Shell", color_hex: "#89e051" },
  bash: { language: "Shell", color_hex: "#89e051" },
  zsh: { language: "Shell", color_hex: "#89e051" },
};

/** Normalizes repository-relative paths for case-insensitive cross-platform joins. */
export function normalizeRepoPathKey(path: string): string {
  return path.replaceAll("\\", "/").replace(/^\.\//, "").toLowerCase();
}

/**
 * Maps a working-tree `FileStatus` to the compact Git status badge (`M`, `A`, `?`).
 * Pure deletions return `null` because deleted files have no working-tree lines to measure.
 */
export function gitStatusBadge(status: Pick<FileStatus, "status_code">): GitStatusBadge | null {
  const code = (status.status_code ?? "").trim();
  if (!code) return null;
  if (code === "?" || code === "??") return "?";
  if (code.includes("D") && !code.includes("A") && !code.includes("M") && !code.includes("R")) {
    return null;
  }
  if (code.startsWith("A")) return "A";
  return "M";
}

/**
 * Returns language metadata if `filePath` is a source code file eligible for coverage synthesis.
 * Non-source files (docs, lockfiles, images, config) return `null`.
 */
export function detectSourceLanguage(filePath: string): SourceLanguageInfo | null {
  const normalized = filePath.replaceAll("\\", "/");
  const base = normalized.slice(normalized.lastIndexOf("/") + 1);
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return null;
  const ext = base.slice(dot + 1).toLowerCase();
  return SOURCE_EXTENSIONS[ext] ?? null;
}

/**
 * Joins `report.files` with working-tree `$repoStore.statuses` without mutating
 * `report.files` or `report.overall`.
 *
 * - Measured files with matching Git status receive their `gitStatus` badge.
 * - Modified, added, or untracked source files absent from `report.files` are
 *   synthesized as `unmeasured: true` rows with zero line counts.
 */
export function mergeCoverageWithGitStatus(
  files: readonly FileCoverageSummary[],
  statuses: readonly FileStatus[],
): CoverageFileRow[] {
  if (statuses.length === 0) {
    return files.map((file) => ({ ...file }));
  }

  const statusByKey = new Map<string, { path: string; badge: GitStatusBadge }>();
  for (const status of statuses) {
    if (!status?.path) continue;
    const badge = gitStatusBadge(status);
    if (!badge) continue;
    const key = normalizeRepoPathKey(status.path);
    const existing = statusByKey.get(key);
    if (!existing) {
      statusByKey.set(key, { path: status.path, badge });
    } else if (existing.badge !== "A" && badge === "A") {
      statusByKey.set(key, { path: status.path, badge: "A" });
    } else if (existing.badge === "?" && badge !== "?") {
      statusByKey.set(key, { path: status.path, badge });
    }
  }

  const seen = new Set<string>();
  const rows: CoverageFileRow[] = files.map((file) => {
    const key = normalizeRepoPathKey(file.path);
    seen.add(key);
    const match = statusByKey.get(key);
    return match ? { ...file, gitStatus: match.badge } : { ...file };
  });

  for (const [key, entry] of statusByKey) {
    if (seen.has(key)) continue;
    const lang = detectSourceLanguage(entry.path);
    if (!lang) continue;
    rows.push({
      path: entry.path,
      language: lang.language,
      color_hex: lang.color_hex,
      lines_found: 0,
      lines_hit: 0,
      percentage: 0,
      gitStatus: entry.badge,
      unmeasured: true,
    });
  }

  return rows;
}

const HUNK_HEADER_RE = /^@@\s+-\d+(?:,\d+)?\s+\+(\d+)(?:,(\d+))?\s+@@/;

/**
 * Extracts 1-based new-file line numbers for all added or modified (`+`) lines
 * from a unified diff string.
 */
export function extractChangedNewLines(diffText: string): Set<number> {
  const changed = new Set<number>();
  if (!diffText) return changed;
  let newLine = 0;
  let inHunk = false;
  for (const rawLine of diffText.split("\n")) {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (line.startsWith("@@ ")) {
      const match = HUNK_HEADER_RE.exec(line);
      if (match) {
        newLine = Number.parseInt(match[1], 10);
        inHunk = Number.isFinite(newLine) && newLine > 0;
      } else {
        inHunk = false;
      }
      continue;
    }
    if (line.startsWith("diff --git ") || line.startsWith("--- ") || line.startsWith("+++ ")) {
      inHunk = false;
      continue;
    }
    if (!inHunk) continue;
    if (line.startsWith("+")) {
      changed.add(newLine);
      newLine += 1;
    } else if (line.startsWith(" ")) {
      newLine += 1;
    }
    // `-` lines and `\ No newline at end of file` do not advance newLine.
  }
  return changed;
}

/** Groups a set of positive integer line numbers into sorted contiguous ranges. */
export function lineSetToBlocks(lines: ReadonlySet<number>, maxLine?: number): LineBlock[] {
  const sorted = [...lines]
    .filter((line) => Number.isInteger(line) && line > 0 && (maxLine === undefined || line <= maxLine))
    .sort((a, b) => a - b);
  const blocks: LineBlock[] = [];
  for (const line of sorted) {
    const last = blocks.at(-1);
    if (last && line === last.end + 1) last.end = line;
    else blocks.push({ start: line, end: line });
  }
  return blocks;
}

/** Returns contiguous blocks of lines that are both changed in Git and uncovered (`hits === 0`). */
export function missedChangedBlocks(
  hits: ReadonlyMap<number, number>,
  changedLines: ReadonlySet<number>,
  sourceLength: number,
): LineBlock[] {
  const missed = new Set<number>();
  for (const line of changedLines) {
    if (line > 0 && line <= sourceLength && hits.get(line) === 0) {
      missed.add(line);
    }
  }
  return lineSetToBlocks(missed, sourceLength);
}

export type DiffLineCoverageSummary =
  | { kind: "unmeasured" }
  | { kind: "no_executable_changes"; totalAdded: number }
  | { kind: "measured"; covered: number; measured: number; percentage: number };

/**
 * Summarizes coverage across added lines (`type === "add"`) in a working-tree diff.
 */
export function summarizeDiffLineCoverage(
  lines: readonly AnnotatedDiffLine[],
  hits: ReadonlyMap<number, number>,
  hasRecords: boolean,
): DiffLineCoverageSummary {
  if (!hasRecords) return { kind: "unmeasured" };
  let covered = 0;
  let measured = 0;
  let totalAdded = 0;
  for (const line of lines) {
    if (line.type !== "add" || line.newNo === undefined) continue;
    totalAdded += 1;
    const hitCount = hits.get(line.newNo);
    if (hitCount === undefined) continue;
    measured += 1;
    if (hitCount > 0) covered += 1;
  }
  if (measured === 0) {
    return { kind: "no_executable_changes", totalAdded };
  }
  return {
    kind: "measured",
    covered,
    measured,
    percentage: (covered / measured) * 100,
  };
}
