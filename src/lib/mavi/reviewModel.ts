/**
 * Model helpers for MaviReviewWorkspace: converts MaviHunks into
 * AnnotatedDiffLine rows (so Split view can reuse `buildSplitRows` from
 * `src/lib/diff/rowModel.ts`) and builds selective `FilePatch` payloads for
 * policy-guarded hunk revert (`cmd_mavi_revert_hunk`).
 */
import type { AnnotatedDiffLine } from "../diff/wordDiff";
import type { DiffLineType, FilePatch, UnifiedDiffLine } from "../diff/patchBuilder";
import type { MaviHunk } from "./types";

export interface MaviReviewHunk {
  readonly id: string;
  readonly hunk: MaviHunk;
  readonly numbered: boolean;
  readonly fromInput: boolean;
  readonly toolName: string | null;
  readonly turn: number | null;
  readonly state: string;
  readonly header: string;
  readonly lines: readonly AnnotatedDiffLine[];
}

/** Converts one `MaviHunk` into `AnnotatedDiffLine` entries with line numbers. */
export function maviHunkToDiffLines(hunk: MaviHunk, numbered: boolean): AnnotatedDiffLine[] {
  let oldNo = hunk.oldStart;
  let newNo = hunk.newStart;
  const out: AnnotatedDiffLine[] = [];
  for (const raw of hunk.lines) {
    if (raw.startsWith("+")) {
      out.push({
        type: "add",
        content: raw.slice(1),
        oldNo: undefined,
        newNo: numbered ? newNo : undefined,
      });
      newNo += 1;
    } else if (raw.startsWith("-")) {
      out.push({
        type: "del",
        content: raw.slice(1),
        oldNo: numbered ? oldNo : undefined,
        newNo: undefined,
      });
      oldNo += 1;
    } else {
      out.push({
        type: "ctx",
        content: raw.length > 0 ? raw.slice(1) : "",
        oldNo: numbered ? oldNo : undefined,
        newNo: numbered ? newNo : undefined,
      });
      oldNo += 1;
      newNo += 1;
    }
  }
  return out;
}

/**
 * Builds a `FilePatch` selecting every addition and deletion in `hunk` so
 * `cmd_mavi_revert_hunk` can validate and reverse-apply it to the worktree.
 */
export function buildRevertHunkPatch(filePath: string, hunk: MaviHunk): FilePatch | null {
  let oldNo = hunk.oldStart;
  let newNo = hunk.newStart;
  const lines: UnifiedDiffLine[] = [];
  let hasChange = false;

  for (const raw of hunk.lines) {
    let lineType: DiffLineType;
    let content: string;
    let oldLineNo: number | undefined;
    let newLineNo: number | undefined;
    let isSelected = false;

    if (raw.startsWith("+")) {
      lineType = "Addition";
      content = raw.slice(1);
      newLineNo = newNo;
      newNo += 1;
      isSelected = true;
      hasChange = true;
    } else if (raw.startsWith("-")) {
      lineType = "Deletion";
      content = raw.slice(1);
      oldLineNo = oldNo;
      oldNo += 1;
      isSelected = true;
      hasChange = true;
    } else {
      lineType = "Context";
      content = raw.length > 0 ? raw.slice(1) : "";
      oldLineNo = oldNo;
      newLineNo = newNo;
      oldNo += 1;
      newNo += 1;
    }

    lines.push({
      line_type: lineType,
      old_line_no: oldLineNo,
      new_line_no: newLineNo,
      content,
      is_selected: isSelected,
    });
  }

  if (!hasChange) return null;

  // `PatchBuilder::build_selective_patch(..., false)` emits `@@ -old_start,old_count +new_start,new_count @@`
  // using the hunk's coordinates directly while inverting +/- rows. For a reverse patch applied to
  // the current worktree, the pre-image (`-`) lives at `hunk.newStart` and the post-image (`+`)
  // restores `hunk.oldStart`, so we swap the coordinates here.
  return {
    old_path: filePath,
    new_path: filePath,
    hunks: [
      {
        old_start: hunk.newStart,
        old_lines: hunk.newLines,
        new_start: hunk.oldStart,
        new_lines: hunk.oldLines,
        header: `@@ -${hunk.newStart},${hunk.newLines} +${hunk.oldStart},${hunk.oldLines} @@`,
        lines,
      },
    ],
  };
}
