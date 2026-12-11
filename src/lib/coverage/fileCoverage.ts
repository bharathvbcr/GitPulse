import { invoke } from "../ipc/invoke";
import type { CoveredLine, FileCoverage } from "./types";
import { isRecord } from "../record";

export function buildHitMap(lines: CoveredLine[]): Map<number, number> {
  const hits = new Map<number, number>();
  for (const line of lines) {
    hits.set(line.line_no, line.hits);
  }
  return hits;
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
  if (value.stale !== undefined && typeof value.stale !== "boolean") {
    throw new Error("cmd_get_file_coverage returned invalid stale flag");
  }
  return value as unknown as FileCoverage;
}



export function fetchFileCoverage(repoPath: string, filePath: string): Promise<FileCoverage> {
  return invoke("cmd_get_file_coverage", { repoPath, filePath }).then(parseFileCoverage);
}

export function hitBadgeClass(hits: number | undefined, stale = false): string {
  const tone =
    hits === undefined
      ? "text-transparent"
      : stale
        ? hits > 0
          ? "text-ok/60 italic"
          : "text-danger/60 italic"
        : hits > 0
          ? "text-ok"
          : "text-danger";
  return `w-8 px-1 text-right text-micro tabular-nums shrink-0 ${tone}`;
}
