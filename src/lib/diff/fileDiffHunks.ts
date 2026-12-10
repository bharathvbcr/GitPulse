import type { AnnotatedDiffLine } from "./wordDiff";
import { parseHunkHeaderNumbers } from "./patchBuilder";

export interface DiffDrawerHunk {
  /** Index of the `@@` header row in the parsed diff array (used by `buildFilePatchForHunk`). */
  headerIndex: number;
  /** Raw `@@ -a,b +c,d @@ ...` header string. */
  header: string;
  /** Optional trailing context label after the closing `@@`. */
  contextHeading: string;
  /** 1-based line in the open file to scroll `CodeViewer` to when clicked. */
  revealLine: number;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  additions: number;
  deletions: number;
  /** Body rows belonging to this hunk (context, additions, deletions, no-newline markers). */
  lines: AnnotatedDiffLine[];
}

const HUNK_CONTEXT_RE = /^@@\s+-\d+(?:,\d+)?\s+\+\d+(?:,\d+)?\s+@@\s*(.*)$/;

/**
 * Groups parsed unified-diff rows into hunk cards for the docked in-place
 * Changes drawer. Preserves each hunk's `headerIndex` in `lines` so hunk-level
 * staging can pass it straight to `buildFilePatchForHunk` without re-parsing.
 */
export function extractDiffDrawerHunks(lines: readonly AnnotatedDiffLine[]): DiffDrawerHunk[] {
  const hunks: DiffDrawerHunk[] = [];
  let current: DiffDrawerHunk | null = null;
  let firstAddLine: number | null = null;

  const finalize = () => {
    if (!current) return;
    current.revealLine =
      firstAddLine !== null
        ? firstAddLine
        : current.newStart > 0
          ? current.newStart
          : Math.max(1, current.oldStart);
    hunks.push(current);
    current = null;
    firstAddLine = null;
  };

  for (let i = 0; i < lines.length; i++) {
    const row = lines[i];
    if (row.type === "hdr" && row.content.startsWith("@@")) {
      finalize();
      const nums = parseHunkHeaderNumbers(row.content);
      const ctxMatch = HUNK_CONTEXT_RE.exec(row.content);
      current = {
        headerIndex: i,
        header: row.content,
        contextHeading: ctxMatch?.[1]?.trim() ?? "",
        revealLine: nums.new_start > 0 ? nums.new_start : Math.max(1, nums.old_start),
        oldStart: nums.old_start,
        oldLines: nums.old_lines,
        newStart: nums.new_start,
        newLines: nums.new_lines,
        additions: 0,
        deletions: 0,
        lines: [],
      };
      continue;
    }

    if (!current) continue;

    if (row.type === "add") {
      current.additions += 1;
      if (firstAddLine === null && row.newNo && row.newNo > 0) {
        firstAddLine = row.newNo;
      }
      current.lines.push(row);
    } else if (row.type === "del") {
      current.deletions += 1;
      current.lines.push(row);
    } else if (row.type === "ctx" || (row.type === "hdr" && row.content.startsWith("\\"))) {
      current.lines.push(row);
    }
  }

  finalize();
  return hunks;
}
