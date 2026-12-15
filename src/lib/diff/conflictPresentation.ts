import { computeWordDiff, type DiffSegment } from "./wordDiff";
import type { ConflictChunk, ConflictLineOrigin } from "./conflict";

export interface ConflictComparisonRow { ours: DiffSegment[]; theirs: DiffSegment[] }

export interface ConflictThreeWayRow {
  ours: DiffSegment[];
  theirs: DiffSegment[];
  base?: DiffSegment[];
  oursOrigin: ConflictLineOrigin;
  baseOrigin: ConflictLineOrigin;
  theirsOrigin: ConflictLineOrigin;
}

/** Highlight small blocks. Large blocks retain their complete text in a plain
 * view, avoiding a quadratic word diff or one DOM node per token/line. */
export function conflictComparisonRows(ours: string, theirs: string): ConflictComparisonRow[] | null {
  if (ours.length + theirs.length > 40_000) return null;
  const left = ours.split("\n"); const right = theirs.split("\n");
  if (Math.max(left.length, right.length) > 200) return null;
  return Array.from({ length: Math.max(left.length, right.length) }, (_, index) => {
    const oldLine = left[index] ?? ""; const newLine = right[index] ?? "";
    const diff = oldLine.length + newLine.length <= 2000
      ? computeWordDiff(oldLine, newLine)
      : { original_segments: [{ kind: "Removed" as const, text: oldLine }], modified_segments: [{ kind: "Added" as const, text: newLine }] };
    return { ours: diff.original_segments, theirs: diff.modified_segments };
  });
}

/** Build synchronized three-pane rows (`Current`, `Base`, `Incoming`) driven by
 * backend per-line change origin tags. */
export function conflictThreeWayRows(chunk: ConflictChunk): ConflictThreeWayRow[] | null {
  const hasBase = chunk.base_content !== null && chunk.base_content !== undefined;
  const baseText = chunk.base_content ?? "";
  if (chunk.ours_content.length + baseText.length + chunk.theirs_content.length > 60_000) return null;
  const oursLines = chunk.ours_content === "" && chunk.ours_crlf.length === 0 ? [] : chunk.ours_content.split("\n");
  const baseLines = !hasBase || (baseText === "" && (chunk.base_crlf?.length ?? 0) === 0) ? [] : baseText.split("\n");
  const theirsLines = chunk.theirs_content === "" && chunk.theirs_crlf.length === 0 ? [] : chunk.theirs_content.split("\n");
  const maxLines = Math.max(oursLines.length, baseLines.length, theirsLines.length);
  if (maxLines > 200) return null;
  if (maxLines === 0) return [];
  const oursOrigins = chunk.ours_line_origins ?? [];
  const baseOrigins = chunk.base_line_origins ?? [];
  const theirsOrigins = chunk.theirs_line_origins ?? [];
  return Array.from({ length: maxLines }, (_, index) => {
    const oLine = oursLines[index] ?? "";
    const bLine = baseLines[index] ?? "";
    const tLine = theirsLines[index] ?? "";
    const oursOrigin: ConflictLineOrigin = oursOrigins[index] ?? (hasBase ? (oLine !== bLine ? (tLine !== bLine ? "Both" : "Ours") : "Unchanged") : (oLine !== tLine ? "Ours" : "Unchanged"));
    const baseOrigin: ConflictLineOrigin = baseOrigins[index] ?? (hasBase ? (oLine !== bLine && tLine !== bLine ? "Both" : oLine !== bLine ? "Ours" : tLine !== bLine ? "Theirs" : "Unchanged") : "Unchanged");
    const theirsOrigin: ConflictLineOrigin = theirsOrigins[index] ?? (hasBase ? (tLine !== bLine ? (oLine !== bLine ? "Both" : "Theirs") : "Unchanged") : (oLine !== tLine ? "Theirs" : "Unchanged"));
    const oursSegs: DiffSegment[] = hasBase
      ? (oLine.length + bLine.length <= 2000
          ? computeWordDiff(bLine, oLine).modified_segments
          : [{ kind: oursOrigin === "Unchanged" ? "Equal" : "Added", text: oLine }])
      : (oLine.length + tLine.length <= 2000
          ? computeWordDiff(oLine, tLine).original_segments
          : [{ kind: oursOrigin === "Unchanged" ? "Equal" : "Removed", text: oLine }]);
    const theirsSegs: DiffSegment[] = hasBase
      ? (tLine.length + bLine.length <= 2000
          ? computeWordDiff(bLine, tLine).modified_segments
          : [{ kind: theirsOrigin === "Unchanged" ? "Equal" : "Added", text: tLine }])
      : (oLine.length + tLine.length <= 2000
          ? computeWordDiff(oLine, tLine).modified_segments
          : [{ kind: theirsOrigin === "Unchanged" ? "Equal" : "Added", text: tLine }]);
    const baseSegs: DiffSegment[] | undefined = hasBase
      ? [{ kind: baseOrigin === "Unchanged" ? "Equal" : "Removed", text: bLine }]
      : undefined;
    return {
      ours: oursSegs,
      base: baseSegs,
      theirs: theirsSegs,
      oursOrigin,
      baseOrigin,
      theirsOrigin,
    };
  });
}
