/**
 * Pure diff, patch-building, split-row pairing, and mutation-guard helpers
 * shared by `MaviHunks.svelte` and `MaviChanges.svelte`.
 */

import type { FilePatch, UnifiedDiffLine } from "../diff/patchBuilder";
import { computeWordDiff, type DiffSegment } from "../diff/wordDiff";
import type { FileChange } from "./changes";
import type { MaviHunk } from "./types";

export interface MaviDiffLine {
  readonly sign: "+" | "-" | " ";
  readonly text: string;
  readonly old: number | null;
  readonly new: number | null;
  readonly segments?: readonly DiffSegment[];
}

export interface MaviSplitRow {
  readonly left: MaviDiffLine | null;
  readonly right: MaviDiffLine | null;
}

const NON_MUTABLE_STATES = new Set<FileChange["latestState"]>([
  "proposed",
  "denied",
  "failed",
  "not_applied",
]);

/**
 * Determines whether local Git mutations (Stage, Unstage, Stage hunk, Discard)
 * are allowed for a Mavi file change, returning an actionable tooltip reason
 * when disabled.
 */
export function canMutateFileChange(
  change: Pick<FileChange, "latestState">,
  root: string | null,
): { allowed: boolean; reason: string | null } {
  if (!root) {
    return {
      allowed: false,
      reason: "Git actions are unavailable for remote SSH threads.",
    };
  }
  if (NON_MUTABLE_STATES.has(change.latestState)) {
    const label =
      change.latestState === "proposed"
        ? "a proposed edit before it is applied"
        : change.latestState === "denied"
          ? "a denied edit"
          : change.latestState === "failed"
            ? "a failed edit"
            : "an edit that was not applied";
    return {
      allowed: false,
      reason: `Cannot stage or discard ${label}.`,
    };
  }
  return { allowed: true, reason: null };
}

/**
 * Converts a numbered `MaviHunk` into a `FilePatch` suitable for
 * `repoStore.stageSelectivePatch`, selecting all additions and deletions in
 * the hunk. Returns `null` when the hunk has no line numbers or no changes.
 */
export function buildFilePatchFromMaviHunk(
  filePath: string,
  hunk: MaviHunk,
): FilePatch | null {
  if (!filePath) return null;
  if (hunk.oldStart === 0 && hunk.newStart === 0 && hunk.oldLines > 0 && hunk.newLines > 0) {
    // Proposed hunk built from tool input with no real file coordinates.
    return null;
  }

  let oldNo = hunk.oldStart;
  let newNo = hunk.newStart;
  const lines: UnifiedDiffLine[] = [];
  let hasAdd = false;
  let hasDel = false;

  for (const raw of hunk.lines) {
    const prefix = raw[0];
    const content = raw.length > 0 ? raw.slice(1) : "";
    if (prefix === "+") {
      hasAdd = true;
      lines.push({
        line_type: "Addition",
        new_line_no: newNo,
        content,
        is_selected: true,
      });
      newNo += 1;
    } else if (prefix === "-") {
      hasDel = true;
      lines.push({
        line_type: "Deletion",
        old_line_no: oldNo,
        content,
        is_selected: true,
      });
      oldNo += 1;
    } else {
      lines.push({
        line_type: "Context",
        old_line_no: oldNo,
        new_line_no: newNo,
        content,
        is_selected: false,
      });
      oldNo += 1;
      newNo += 1;
    }
  }

  if (!hasAdd && !hasDel) return null;

  const createsFile = hunk.oldStart === 0 && hunk.oldLines === 0 && !hasDel;
  const deletesFile = hunk.newStart === 0 && hunk.newLines === 0 && !hasAdd;

  return {
    old_path: createsFile ? "/dev/null" : filePath,
    new_path: deletesFile ? "/dev/null" : filePath,
    hunks: [
      {
        old_start: hunk.oldStart,
        old_lines: hunk.oldLines,
        new_start: hunk.newStart,
        new_lines: hunk.newLines,
        header: `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`,
        lines,
      },
    ],
  };
}

/**
 * Expands a `MaviHunk` into numbered lines and attaches intra-line word-diff
 * segments to paired deletion/addition runs.
 */
export function annotateMaviHunkLines(hunk: MaviHunk, numbered: boolean): MaviDiffLine[] {
  let oldNo = hunk.oldStart;
  let newNo = hunk.newStart;
  const rawLines: Array<{
    sign: "+" | "-" | " ";
    text: string;
    old: number | null;
    new: number | null;
    segments?: DiffSegment[];
  }> = [];

  for (const raw of hunk.lines) {
    const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as "+" | "-" | " ";
    const text = raw.length ? raw.slice(1) : "";
    rawLines.push({
      sign,
      text,
      old: numbered && sign !== "+" ? oldNo : null,
      new: numbered && sign !== "-" ? newNo : null,
    });
    if (sign !== "+") oldNo += 1;
    if (sign !== "-") newNo += 1;
  }

  // Pair contiguous deletion runs with the immediately following addition runs
  // to compute intra-line word diffs.
  let i = 0;
  while (i < rawLines.length) {
    if (rawLines[i]!.sign !== "-") {
      i += 1;
      continue;
    }
    const delStart = i;
    while (i < rawLines.length && rawLines[i]!.sign === "-") i += 1;
    const delEnd = i;
    const addStart = i;
    while (i < rawLines.length && rawLines[i]!.sign === "+") i += 1;
    const addEnd = i;

    const pairs = Math.min(delEnd - delStart, addEnd - addStart);
    for (let k = 0; k < pairs; k += 1) {
      const delLine = rawLines[delStart + k]!;
      const addLine = rawLines[addStart + k]!;
      const diff = computeWordDiff(delLine.text, addLine.text);
      delLine.segments = diff.original_segments;
      addLine.segments = diff.modified_segments;
    }
  }

  return rawLines;
}

/**
 * Pairs annotated unified diff lines into side-by-side rows for Split mode.
 */
export function buildSplitRows(lines: readonly MaviDiffLine[]): MaviSplitRow[] {
  const rows: MaviSplitRow[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    if (line.sign === " ") {
      rows.push({ left: line, right: line });
      i += 1;
      continue;
    }
    const dels: MaviDiffLine[] = [];
    while (i < lines.length && lines[i]!.sign === "-") {
      dels.push(lines[i]!);
      i += 1;
    }
    const adds: MaviDiffLine[] = [];
    while (i < lines.length && lines[i]!.sign === "+") {
      adds.push(lines[i]!);
      i += 1;
    }
    const count = Math.max(dels.length, adds.length);
    for (let k = 0; k < count; k += 1) {
      rows.push({
        left: dels[k] ?? null,
        right: adds[k] ?? null,
      });
    }
  }
  return rows;
}

/**
 * Extracts copyable source text from a hunk without diff markers (`+`/`-`/` `).
 * Prefers the new-side code (context + additions); falls back to removed lines
 * for deletion-only hunks.
 */
export function extractHunkCopyText(hunk: MaviHunk): string {
  const newSide = hunk.lines
    .filter((l) => !l.startsWith("-"))
    .map((l) => (l.length > 0 ? l.slice(1) : ""));
  if (newSide.length > 0) return newSide.join("\n");
  return hunk.lines.map((l) => (l.length > 0 ? l.slice(1) : "")).join("\n");
}
