/**
 * Pure adapter between Mavi's `MaviHunk[]` model and Waylode's shared diff
 * helpers (`computeWordDiff`, `composeLineSpans`, `buildSplitRows`,
 * `expandDiffLinesWithContext`).
 *
 * Keeping conversion, word-diff pairing, span composition, and non-destructive
 * display windowing here lets `MaviHunks.svelte` stay thin and lets unit tests
 * verify every invariant directly.
 */
import type { MaviHunk } from "./types";
import { computeWordDiff, type AnnotatedDiffLine } from "../diff/wordDiff";
import { composeLineSpans, type DiffSpan } from "../diff/highlight";
import type { SplitRow } from "../diff/rowModel";
import type { SupportedLanguage } from "../files/syntaxHighlight";

export const PROPOSED_HEADER = "Proposed: line numbers are known once it is applied";

/**
 * Converts `MaviHunk[]` into `AnnotatedDiffLine[]` suitable for
 * `expandDiffLinesWithContext` and `buildSplitRows`.
 *
 * Numbered hunks emit standard `@@ -oldStart,oldLines +newStart,newLines @@`
 * headers so `expandDiffLinesWithContext` can parse their line bounds directly.
 */
export function hunksToAnnotatedLines(
  hunks: readonly MaviHunk[],
  numbered: boolean,
): AnnotatedDiffLine[] {
  const out: AnnotatedDiffLine[] = [];
  for (const hunk of hunks) {
    const header = numbered
      ? `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`
      : PROPOSED_HEADER;
    out.push({ type: "hdr", content: header });

    let oldNo = hunk.oldStart;
    let newNo = hunk.newStart;
    for (const raw of hunk.lines) {
      if (raw.startsWith("+")) {
        out.push({
          type: "add",
          content: raw,
          newNo: numbered ? newNo : undefined,
        });
        newNo += 1;
      } else if (raw.startsWith("-")) {
        out.push({
          type: "del",
          content: raw,
          oldNo: numbered ? oldNo : undefined,
        });
        oldNo += 1;
      } else {
        const content = raw.startsWith(" ") ? raw : ` ${raw}`;
        out.push({
          type: "ctx",
          content,
          oldNo: numbered ? oldNo : undefined,
          newNo: numbered ? newNo : undefined,
        });
        oldNo += 1;
        newNo += 1;
      }
    }
  }
  return out;
}

/**
 * Pairs adjacent deletion and addition runs (`del[k]` with `add[k]`) using
 * `computeWordDiff`, matching `buildSplitRows` pairing exactly.
 *
 * Returns a new array of shallow-cloned line objects so callers never mutate
 * cached `baseLines`.
 */
export function annotateMaviLines(lines: readonly AnnotatedDiffLine[]): AnnotatedDiffLine[] {
  const out = lines.map((line) =>
    line.type === "del" || line.type === "add" ? { ...line } : line,
  );
  let i = 0;
  while (i < out.length) {
    if (out[i].type === "del") {
      const delStart = i;
      while (i < out.length && out[i].type === "del") i += 1;
      const addStart = i;
      while (i < out.length && out[i].type === "add") i += 1;
      const pairCount = Math.min(addStart - delStart, i - addStart);
      for (let k = 0; k < pairCount; k += 1) {
        const delLine = out[delStart + k];
        const addLine = out[addStart + k];
        const diff = computeWordDiff(delLine.content.slice(1), addLine.content.slice(1));
        delLine.segments = diff.original_segments;
        addLine.segments = diff.modified_segments;
      }
    } else {
      i += 1;
    }
  }
  return out;
}

/** Strips the leading `+`/`-`/` ` diff marker from a diff line's text. */
export function lineBodyText(line: AnnotatedDiffLine): string {
  if (line.type === "add" || line.type === "del") return line.content.slice(1);
  if (line.type === "ctx" && line.content.startsWith(" ")) return line.content.slice(1);
  return line.content;
}

/** Composes syntax tokens and intra-line word-diff spans for one diff line. */
export function composeMaviLineSpans(
  line: AnnotatedDiffLine,
  language: SupportedLanguage,
): DiffSpan[] {
  const text = lineBodyText(line);
  return composeLineSpans(
    text,
    language,
    line.segments,
    line.type === "del" ? "Removed" : "Added",
  );
}

/**
 * Non-destructive display windowing for unified diff lines.
 *
 * Counts only content lines (`add` / `del` / `ctx`) toward `limit` while
 * keeping each hunk's header if at least one of its content lines fits.
 */
export function windowUnifiedLines(
  lines: readonly AnnotatedDiffLine[],
  limit: number,
): { visible: AnnotatedDiffLine[]; hidden: number } {
  const visible: AnnotatedDiffLine[] = [];
  let budget = Math.max(0, limit);
  let hidden = 0;
  let pendingHeader: AnnotatedDiffLine | null = null;

  for (const line of lines) {
    if (line.type === "hdr" || line.type === "meta" || line.type === "binary") {
      pendingHeader = line;
      continue;
    }
    if (budget > 0) {
      if (pendingHeader) {
        visible.push(pendingHeader);
        pendingHeader = null;
      }
      visible.push(line);
      budget -= 1;
    } else {
      hidden += 1;
    }
  }
  return { visible, hidden };
}

/**
 * Non-destructive display windowing for side-by-side split rows.
 *
 * Counts code rows toward `limit` while keeping each hunk's header row if at
 * least one code row under it fits.
 */
export function windowSplitRows(
  rows: readonly SplitRow[],
  limit: number,
): { visible: SplitRow[]; hidden: number } {
  const visible: SplitRow[] = [];
  let budget = Math.max(0, limit);
  let hidden = 0;
  let pendingHeader: SplitRow | null = null;

  for (const row of rows) {
    if (row.kind === "span") {
      pendingHeader = row;
      continue;
    }
    if (budget > 0) {
      if (pendingHeader) {
        visible.push(pendingHeader);
        pendingHeader = null;
      }
      visible.push(row);
      budget -= 1;
    } else {
      hidden += 1;
    }
  }
  return { visible, hidden };
}
