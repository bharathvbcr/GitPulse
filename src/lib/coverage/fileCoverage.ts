import { invoke } from "../ipc/invoke";
import type { CoveredLine, FileCoverage } from "./types";
import { isRecord } from "../record";

export interface LineBranchCounts {
  found: number;
  hit: number;
}

export function buildHitMap(lines: CoveredLine[]): Map<number, number> {
  const hits = new Map<number, number>();
  for (const line of lines) {
    hits.set(line.line_no, line.hits);
  }
  return hits;
}

/**
 * Extracts per-line branch totals for lines that carry instrumented branches.
 * Lines without branch data are omitted so line-only formats pay zero overhead.
 */
export function buildBranchMap(lines: CoveredLine[]): Map<number, LineBranchCounts> {
  const branches = new Map<number, LineBranchCounts>();
  for (const line of lines) {
    const found = line.branches_found;
    if (typeof found === "number" && Number.isFinite(found) && found > 0) {
      const rawHit = typeof line.branches_hit === "number" && Number.isFinite(line.branches_hit)
        ? line.branches_hit
        : 0;
      const foundInt = Math.trunc(found);
      const hitInt = Math.min(foundInt, Math.max(0, Math.trunc(rawHit)));
      branches.set(line.line_no, { found: foundInt, hit: hitInt });
    }
  }
  return branches;
}

export function isPartialBranch(branch: LineBranchCounts | undefined): boolean {
  return branch !== undefined && branch.found > 0 && branch.hit < branch.found;
}

export function parseFileCoverage(value: unknown): FileCoverage {
  if (!isRecord(value) || !Array.isArray(value.lines)) {
    throw new Error("cmd_get_file_coverage returned no line map");
  }
  if (
    typeof value.path !== "string" ||
    typeof value.language !== "string" ||
    typeof value.color_hex !== "string"
  ) {
    throw new Error("cmd_get_file_coverage omitted file identity");
  }
  if (
    !isRecord(value.totals) ||
    typeof value.totals.lines_found !== "number" ||
    typeof value.totals.lines_hit !== "number" ||
    typeof value.totals.percentage !== "number"
  ) {
    throw new Error("cmd_get_file_coverage omitted totals");
  }
  if (typeof value.truncated !== "boolean" || typeof value.lines_truncated !== "boolean") {
    throw new Error("cmd_get_file_coverage omitted truncation flags");
  }
  return value as unknown as FileCoverage;
}



export function fetchFileCoverage(repoPath: string, filePath: string): Promise<FileCoverage> {
  return invoke("cmd_get_file_coverage", { repoPath, filePath }).then(parseFileCoverage);
}

export function hitBadgeClass(hits: number | undefined): string {
  const tone =
    hits === undefined ? "text-transparent" : hits > 0 ? "text-ok" : "text-danger";
  return `w-8 px-1 text-right text-micro tabular-nums shrink-0 ${tone}`;
}
