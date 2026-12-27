// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ReviewCommentSide } from "./reviewComments";
import type { UnifiedDiffLine } from "./unifiedPatch";

export interface LineRange {
  readonly startLine: number;
  readonly endLine: number;
}

/**
 * Normalizes a Waylode diff side (`old`, `new`, `ctx`) into the GitHub diff
 * side (`LEFT` vs `RIGHT`) so range selections stay on one side of the diff.
 */
export function diffSideGroup(side: ReviewCommentSide): "LEFT" | "RIGHT" {
  return side === "old" ? "LEFT" : "RIGHT";
}

/**
 * Whether two lines belong to the same side of a unified diff and can form a
 * single multi-line review comment range (`old` pairs with `old`; `new` and
 * `ctx` both live on the `RIGHT` side and share `newLine` numbering).
 */
export function isCompatibleDiffSide(a: ReviewCommentSide, b: ReviewCommentSide): boolean {
  return diffSideGroup(a) === diffSideGroup(b);
}

/** Orders two 1-based line numbers into an inclusive `[startLine, endLine]` range. */
export function computeLineRange(anchorLine: number, targetLine: number): LineRange {
  const start = Math.max(1, Math.min(anchorLine, targetLine));
  const end = Math.max(1, Math.max(anchorLine, targetLine));
  return { startLine: start, endLine: end };
}

/** Returns the 1-based line number of `line` on the requested diff side, or 0 if absent. */
export function lineNumberForSide(line: UnifiedDiffLine, side: ReviewCommentSide): number {
  if (line.kind === "meta") return 0;
  if (side === "old") return line.kind === "add" ? 0 : (line.oldLine ?? 0);
  return line.kind === "del" ? 0 : (line.newLine ?? line.oldLine ?? 0);
}

/** Formats a single-line or multi-line anchor label such as `src/a.ts:10-14`. */
export function formatLineRange(filePath: string, startLine: number, endLine: number): string {
  return endLine > startLine ? `${filePath}:${startLine}-${endLine}` : `${filePath}:${startLine}`;
}

/**
 * Extracts a formatted diff snippet covering `[startLine, endLine]` on one diff
 * side across the provided diff lines.
 */
export function buildRangeSnippet(
  lines: readonly UnifiedDiffLine[],
  side: ReviewCommentSide,
  startLine: number,
  endLine: number,
): string {
  const out: string[] = [];
  for (const line of lines) {
    const num = lineNumberForSide(line, side);
    if (num < startLine || num > endLine) continue;
    const prefix = line.kind === "add" ? "+" : line.kind === "del" ? "-" : " ";
    out.push(`${prefix} ${line.text}`);
  }
  return out.join("\n");
}
