import type { UnifiedDiffHunk, UnifiedDiffLine, UnifiedPatchFile } from "./unifiedPatch";

export const CONTEXT_EXPAND_STEP = 20;
export const MAX_CONTEXT_EXPAND_LINES = 500;

/** Mirrors `ContextLine` in `src-tauri/src/diff/context_expand.rs`. */
export interface ContextLine {
  lineNumber: number;
  text: string;
}

/** Mirrors `ContextLinesSlice` in `src-tauri/src/diff/context_expand.rs`. */
export interface ContextLinesSlice {
  filePath: string;
  startLine: number;
  endLine: number;
  totalLines: number;
  lines: ContextLine[];
  truncated: boolean;
}

/** Sparse 1-based line cache for one file so bounded IPC slices accumulate without full-file reads. */
export interface FileContextSparseCache {
  lines: Map<number, string>;
  totalLines: number | null;
}

export type FileContextCacheEntry = readonly string[] | FileContextSparseCache;

export type ReadContextLinesFn = (
  filePath: string,
  startLine: number,
  endLine: number,
) => Promise<ContextLinesSlice>;

export function isSparseCache(entry: FileContextCacheEntry): entry is FileContextSparseCache {
  return !Array.isArray(entry);
}

export function getCachedLine(
  entry: FileContextCacheEntry | undefined,
  lineNumber: number,
): string | undefined {
  if (!entry || lineNumber < 1) return undefined;
  if (isSparseCache(entry)) {
    return entry.lines.get(lineNumber);
  }
  return lineNumber <= entry.length ? entry[lineNumber - 1] : undefined;
}

export function getCachedTotalLines(entry: FileContextCacheEntry | undefined): number | null {
  if (!entry) return null;
  if (isSparseCache(entry)) {
    return entry.totalLines;
  }
  return entry.length;
}

export function hasAllLinesInRange(
  entry: FileContextCacheEntry | undefined,
  startLine: number,
  endLine: number,
): boolean {
  if (!entry || startLine < 1 || endLine < startLine) return false;
  if (!isSparseCache(entry)) {
    return endLine <= entry.length;
  }
  for (let ln = startLine; ln <= endLine; ln += 1) {
    if (!entry.lines.has(ln)) return false;
  }
  return true;
}

export function mergeContextSlice(
  existing: FileContextSparseCache | undefined,
  slice: ContextLinesSlice,
): FileContextSparseCache {
  const lines = new Map(existing?.lines ?? []);
  for (const item of slice.lines) {
    lines.set(item.lineNumber, item.text);
  }
  return {
    lines,
    totalLines: slice.totalLines,
  };
}

export interface UnifiedHunkExpansionMeta {
  key: string;
  filePath: string;
  canExpandAbove: number;
  canExpandBelow: boolean;
  canExpandBelowCount: number | null;
  /** 1-based end line for the next upward expansion request (inclusive). */
  aboveEndLine: number;
  /** 1-based start line for the next downward expansion request (inclusive). */
  belowStartLine: number;
}

export interface ExpandedUnifiedHunk {
  hunk: UnifiedDiffHunk;
  meta: UnifiedHunkExpansionMeta;
}

const HUNK_HEADER_RE = /^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@(.*)$/;

function parseHunkCounts(header: string): {
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  suffix: string;
} {
  const match = HUNK_HEADER_RE.exec(header);
  if (!match) {
    return { oldStart: 1, oldLines: 0, newStart: 1, newLines: 0, suffix: "" };
  }
  return {
    oldStart: Number.parseInt(match[1], 10),
    oldLines: match[2] === undefined ? 1 : Number.parseInt(match[2], 10),
    newStart: Number.parseInt(match[3], 10),
    newLines: match[4] === undefined ? 1 : Number.parseInt(match[4], 10),
    suffix: match[5] ?? "",
  };
}

/**
 * Splices expanded context lines into a `UnifiedPatchFile`'s hunks without
 * mutating the original hunks or shifting existing line numbers. Tracks
 * remaining gap bounds per adjacent hunk pair so overlapping upward and
 * downward expansions never duplicate lines.
 */
export function expandUnifiedPatchFileWithContext(
  file: UnifiedPatchFile,
  fileKey: string,
  cacheEntry: FileContextCacheEntry | undefined,
  expandedAbove: ReadonlyMap<string, number>,
  expandedBelow: ReadonlyMap<string, number>,
): ExpandedUnifiedHunk[] {
  const isDeleted = file.status === "deleted";
  const totalLines = getCachedTotalLines(cacheEntry);
  const hunks = file.hunks;

  // Pass 1: extract anchor bounds for every hunk in the file.
  const bounds = hunks.map((hunk) => {
    const counts = parseHunkCounts(hunk.header);
    const firstBody = hunk.lines.find((l) => l.kind !== "meta");
    let lastBody: UnifiedDiffLine | undefined;
    for (let i = hunk.lines.length - 1; i >= 0; i -= 1) {
      if (hunk.lines[i].kind !== "meta") {
        lastBody = hunk.lines[i];
        break;
      }
    }
    const firstNew = firstBody?.newLine ?? counts.newStart;
    const firstOld = firstBody?.oldLine ?? counts.oldStart;
    const lastNew = lastBody?.newLine ?? counts.newStart + Math.max(0, counts.newLines - 1);
    const lastOld = lastBody?.oldLine ?? counts.oldStart + Math.max(0, counts.oldLines - 1);
    return { counts, firstNew, firstOld, lastNew, lastOld };
  });

  // Pass 2: compute non-overlapping actual expansions per hunk.
  const actualBelowByIdx: number[] = new Array(hunks.length).fill(0);
  const actualAboveByIdx: number[] = new Array(hunks.length).fill(0);

  let prevEndNew = 0;
  for (let idx = 0; idx < hunks.length; idx += 1) {
    const key = `${fileKey}\u0000${idx}`;
    const b = bounds[idx];
    const minNewAbove = Math.max(1, prevEndNew + 1);
    const gapAbove = b.firstNew > 0 ? Math.max(0, b.firstNew - minNewAbove) : 0;
    const gapOld = b.firstOld > 0 ? b.firstOld - 1 : 0;

    const reqAbove = !isDeleted ? (expandedAbove.get(key) ?? 0) : 0;
    const maxPossibleAbove = Math.min(reqAbove, gapAbove, gapOld);
    let actualAbove = 0;
    if (cacheEntry && maxPossibleAbove > 0) {
      for (let offset = 1; offset <= maxPossibleAbove; offset += 1) {
        if (getCachedLine(cacheEntry, b.firstNew - offset) === undefined) break;
        actualAbove += 1;
      }
    }
    actualAboveByIdx[idx] = actualAbove;

    const hasNext = idx + 1 < hunks.length;
    const nextFirstNew = hasNext ? bounds[idx + 1].firstNew : null;
    const pairGapBelow =
      hasNext && nextFirstNew !== null && b.lastNew > 0
        ? Math.max(0, nextFirstNew - b.lastNew - 1)
        : null;
    const eofGapBelow =
      totalLines !== null && b.lastNew > 0 ? Math.max(0, totalLines - b.lastNew) : null;

    let maxBelowLimit: number | null;
    if (pairGapBelow !== null && eofGapBelow !== null) {
      maxBelowLimit = Math.min(pairGapBelow, eofGapBelow);
    } else if (pairGapBelow !== null) {
      maxBelowLimit = pairGapBelow;
    } else {
      maxBelowLimit = eofGapBelow;
    }

    const reqBelow = !isDeleted ? (expandedBelow.get(key) ?? 0) : 0;
    const maxPossibleBelow =
      maxBelowLimit !== null ? Math.min(reqBelow, maxBelowLimit) : reqBelow;
    let actualBelow = 0;
    if (cacheEntry && maxPossibleBelow > 0 && b.lastNew > 0) {
      for (let offset = 1; offset <= maxPossibleBelow; offset += 1) {
        if (getCachedLine(cacheEntry, b.lastNew + offset) === undefined) break;
        actualBelow += 1;
      }
    }
    actualBelowByIdx[idx] = actualBelow;
    prevEndNew = Math.max(prevEndNew, b.lastNew + actualBelow);
  }

  // Pass 3: assemble spliced hunks and remaining gap metadata.
  return hunks.map((hunk, idx) => {
    const key = `${fileKey}\u0000${idx}`;
    const b = bounds[idx];
    const actualAbove = actualAboveByIdx[idx];
    const actualBelow = actualBelowByIdx[idx];

    const aboveRows: UnifiedDiffLine[] = [];
    for (let offset = actualAbove; offset >= 1; offset -= 1) {
      const newNo = b.firstNew - offset;
      const oldNo = b.firstOld - offset;
      const text = getCachedLine(cacheEntry, newNo);
      if (text !== undefined) {
        aboveRows.push({
          kind: "ctx",
          oldLine: oldNo >= 1 ? oldNo : null,
          newLine: newNo,
          text,
        });
      }
    }

    const belowRows: UnifiedDiffLine[] = [];
    for (let offset = 1; offset <= actualBelow; offset += 1) {
      const newNo = b.lastNew + offset;
      const oldNo = b.lastOld + offset;
      const text = getCachedLine(cacheEntry, newNo);
      if (text !== undefined) {
        belowRows.push({
          kind: "ctx",
          oldLine: oldNo >= 1 ? oldNo : null,
          newLine: newNo,
          text,
        });
      }
    }

    const prevEnd = idx > 0 ? bounds[idx - 1].lastNew + actualBelowByIdx[idx - 1] : 0;
    const minNewAbove = Math.max(1, prevEnd + 1);
    const totalGapAbove = b.firstNew > 0 ? Math.max(0, b.firstNew - minNewAbove) : 0;
    const remainingAbove =
      isDeleted || file.binary || !file.path || b.firstOld <= 1
        ? 0
        : Math.max(0, totalGapAbove - actualAbove);

    const hasNext = idx + 1 < hunks.length;
    let canExpandBelowCount: number | null;
    if (hasNext) {
      const nextFirstNew = bounds[idx + 1].firstNew;
      const pairGap =
        b.lastNew > 0 && nextFirstNew > 0 ? Math.max(0, nextFirstNew - b.lastNew - 1) : 0;
      const cappedPairGap =
        totalLines !== null && b.lastNew > 0
          ? Math.min(pairGap, Math.max(0, totalLines - b.lastNew))
          : pairGap;
      canExpandBelowCount = Math.max(0, cappedPairGap - actualBelow - actualAboveByIdx[idx + 1]);
    } else if (totalLines !== null && b.lastNew > 0) {
      canExpandBelowCount = Math.max(0, totalLines - b.lastNew - actualBelow);
    } else {
      canExpandBelowCount = null;
    }

    const canExpandBelow =
      !isDeleted &&
      !file.binary &&
      file.path.length > 0 &&
      b.lastNew > 0 &&
      (canExpandBelowCount === null || canExpandBelowCount > 0);

    let header = hunk.header;
    if (aboveRows.length > 0 || belowRows.length > 0) {
      const nextOldStart = Math.max(1, b.counts.oldStart - aboveRows.length);
      const nextOldLines = b.counts.oldLines + aboveRows.length + belowRows.length;
      const nextNewStart = Math.max(1, b.counts.newStart - aboveRows.length);
      const nextNewLines = b.counts.newLines + aboveRows.length + belowRows.length;
      header = `@@ -${nextOldStart},${nextOldLines} +${nextNewStart},${nextNewLines} @@${b.counts.suffix}`;
    }

    const splicedHunk: UnifiedDiffHunk =
      aboveRows.length > 0 || belowRows.length > 0
        ? {
            ...hunk,
            header,
            oldStart: Math.max(1, b.counts.oldStart - aboveRows.length),
            newStart: Math.max(1, b.counts.newStart - aboveRows.length),
            lines: [...aboveRows, ...hunk.lines, ...belowRows],
          }
        : hunk;

    return {
      hunk: splicedHunk,
      meta: {
        key,
        filePath: file.path,
        canExpandAbove: remainingAbove,
        canExpandBelow,
        canExpandBelowCount,
        aboveEndLine: Math.max(0, b.firstNew - actualAbove - 1),
        belowStartLine: b.lastNew + actualBelow + 1,
      },
    };
  });
}
