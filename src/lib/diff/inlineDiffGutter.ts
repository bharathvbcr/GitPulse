import { parseHunkHeaderNumbers } from "./patchBuilder";
import type { AnnotatedDiffLine } from "./wordDiff";

export type InlineDiffSource = "unstaged" | "staged";
export type InlineDiffMarkerKind = "add" | "modify" | "delete";

export interface InlineDiffHunk {
  id: string;
  source: InlineDiffSource;
  /** Index of the `@@` header row inside the parsed `AnnotatedDiffLine[]`. */
  hunkHeaderIndex: number;
  header: string;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  /** 1-based line number in the document where this hunk anchors. */
  anchorLine: number;
  /** 1-based last line number in the document covered by this hunk. */
  endLine: number;
  kind: InlineDiffMarkerKind;
  addedCount: number;
  deletedCount: number;
  /** Body rows of this hunk (ctx / add / del) for the hunk peek popover. */
  lines: AnnotatedDiffLine[];
  /** Indices in the source `AnnotatedDiffLine[]` that are `add` or `del`. */
  changeIndices: number[];
}

export interface GutterMarker {
  kind: InlineDiffMarkerKind;
  /** Primary source displayed on the gutter bar (unstaged wins when both exist). */
  source: InlineDiffSource;
  hasUnstaged: boolean;
  hasStaged: boolean;
  /** Primary hunk opened when clicking this gutter marker. */
  hunkId: string;
  unstagedHunkId: string | null;
  stagedHunkId: string | null;
  deletedCount: number;
}

export interface InlineDiffModel {
  hunks: InlineDiffHunk[];
  hunksById: Map<string, InlineDiffHunk>;
  markersByLine: Map<number, GutterMarker>;
  totalAdded: number;
  totalDeleted: number;
}

export const EMPTY_INLINE_DIFF_MODEL: InlineDiffModel = {
  hunks: [],
  hunksById: new Map(),
  markersByLine: new Map(),
  totalAdded: 0,
  totalDeleted: 0,
};

interface ExtractedHunks {
  hunks: InlineDiffHunk[];
  lineMarkers: Array<{ line: number; kind: InlineDiffMarkerKind; hunkId: string; deletedCount: number }>;
}

/**
 * Extracts hunks and per-line gutter markers from a single parsed unified diff.
 * Runs in O(diffLines) time so large files stay responsive under VirtualList.
 */
function extractFromParsedDiff(
  parsed: readonly AnnotatedDiffLine[],
  source: InlineDiffSource,
): ExtractedHunks {
  const hunks: InlineDiffHunk[] = [];
  const lineMarkers: ExtractedHunks["lineMarkers"] = [];

  let i = 0;
  let hunkOrdinal = 0;
  while (i < parsed.length) {
    const row = parsed[i];
    if (row.type !== "hdr" || !row.content.startsWith("@@")) {
      i += 1;
      continue;
    }

    const hunkHeaderIndex = i;
    const nums = parseHunkHeaderNumbers(row.content);
    const bodyLines: AnnotatedDiffLine[] = [];
    const changeIndices: number[] = [];
    let addedCount = 0;
    let deletedCount = 0;

    let j = i + 1;
    while (j < parsed.length) {
      const next = parsed[j];
      if (next.type === "hdr" && next.content.startsWith("@@")) break;
      if (next.type === "meta" && next.content.startsWith("diff --git ")) break;
      if (next.type === "ctx" || next.type === "add" || next.type === "del") {
        bodyLines.push(next);
        if (next.type === "add") {
          addedCount += 1;
          changeIndices.push(j);
        } else if (next.type === "del") {
          deletedCount += 1;
          changeIndices.push(j);
        }
      }
      j += 1;
    }

    i = j;

    if (changeIndices.length === 0) continue;

    const hunkId = `${source}:${hunkOrdinal}`;
    hunkOrdinal += 1;

    // Walk contiguous change blocks inside the hunk to distinguish pure adds,
    // modified blocks (deletions paired with additions), and pure delete anchors.
    let currentNewLine = Math.max(1, nums.new_start);
    let minLine = Number.POSITIVE_INFINITY;
    let maxLine = 0;
    let b = 0;

    while (b < bodyLines.length) {
      const line = bodyLines[b];
      if (line.type === "ctx") {
        if (line.newNo !== undefined) {
          currentNewLine = line.newNo + 1;
        } else {
          currentNewLine += 1;
        }
        b += 1;
        continue;
      }

      // Collect contiguous del/add block
      let blockDels = 0;
      const blockAddLines: number[] = [];
      const blockStartLine = currentNewLine;

      while (b < bodyLines.length && (bodyLines[b].type === "del" || bodyLines[b].type === "add")) {
        const cur = bodyLines[b];
        if (cur.type === "del") {
          blockDels += 1;
        } else {
          const lineNo = cur.newNo ?? currentNewLine;
          blockAddLines.push(lineNo);
          currentNewLine = lineNo + 1;
        }
        b += 1;
      }

      if (blockAddLines.length > 0) {
        const kind: InlineDiffMarkerKind = blockDels > 0 ? "modify" : "add";
        for (const lineNo of blockAddLines) {
          lineMarkers.push({ line: lineNo, kind, hunkId, deletedCount: blockDels });
          if (lineNo < minLine) minLine = lineNo;
          if (lineNo > maxLine) maxLine = lineNo;
        }
      } else if (blockDels > 0) {
        // Pure deletion: anchor on the line immediately after (or the preceding
        // line if deletion happened at EOF).
        const anchor = Math.max(1, blockStartLine);
        lineMarkers.push({ line: anchor, kind: "delete", hunkId, deletedCount: blockDels });
        if (anchor < minLine) minLine = anchor;
        if (anchor > maxLine) maxLine = anchor;
      }
    }

    const anchorLine = Number.isFinite(minLine) ? minLine : Math.max(1, nums.new_start);
    const endLine = maxLine > 0 ? maxLine : anchorLine;
    const hunkKind: InlineDiffMarkerKind =
      addedCount > 0 && deletedCount > 0
        ? "modify"
        : addedCount > 0
          ? "add"
          : "delete";

    hunks.push({
      id: hunkId,
      source,
      hunkHeaderIndex,
      header: row.content,
      oldStart: nums.old_start,
      oldLines: nums.old_lines,
      newStart: nums.new_start,
      newLines: nums.new_lines,
      anchorLine,
      endLine,
      kind: hunkKind,
      addedCount,
      deletedCount,
      lines: bodyLines,
      changeIndices,
    });
  }

  return { hunks, lineMarkers };
}

/**
 * Builds the combined gutter marker index and sorted hunk list from parsed
 * unstaged (working tree vs index) and staged (index vs HEAD) unified diffs.
 */
export function buildInlineDiffModel(
  unstagedParsed: readonly AnnotatedDiffLine[],
  stagedParsed: readonly AnnotatedDiffLine[],
): InlineDiffModel {
  if (unstagedParsed.length === 0 && stagedParsed.length === 0) {
    return EMPTY_INLINE_DIFF_MODEL;
  }

  const staged = extractFromParsedDiff(stagedParsed, "staged");
  const unstaged = extractFromParsedDiff(unstagedParsed, "unstaged");

  const markersByLine = new Map<number, GutterMarker>();

  for (const m of staged.lineMarkers) {
    const existing = markersByLine.get(m.line);
    if (!existing) {
      markersByLine.set(m.line, {
        kind: m.kind,
        source: "staged",
        hasUnstaged: false,
        hasStaged: true,
        hunkId: m.hunkId,
        unstagedHunkId: null,
        stagedHunkId: m.hunkId,
        deletedCount: m.deletedCount,
      });
    } else if (m.kind === "modify" || (existing.kind === "delete" && m.kind === "add")) {
      existing.kind = "modify";
      existing.deletedCount = Math.max(existing.deletedCount, m.deletedCount);
    }
  }

  for (const m of unstaged.lineMarkers) {
    const existing = markersByLine.get(m.line);
    if (!existing) {
      markersByLine.set(m.line, {
        kind: m.kind,
        source: "unstaged",
        hasUnstaged: true,
        hasStaged: false,
        hunkId: m.hunkId,
        unstagedHunkId: m.hunkId,
        stagedHunkId: null,
        deletedCount: m.deletedCount,
      });
    } else {
      existing.kind = m.kind;
      existing.source = "unstaged";
      existing.hasUnstaged = true;
      existing.hunkId = m.hunkId;
      existing.unstagedHunkId = m.hunkId;
      existing.deletedCount = m.deletedCount;
    }
  }

  const hunks = [...unstaged.hunks, ...staged.hunks].sort((a, b) => {
    if (a.anchorLine !== b.anchorLine) return a.anchorLine - b.anchorLine;
    if (a.source === b.source) return a.hunkHeaderIndex - b.hunkHeaderIndex;
    return a.source === "unstaged" ? -1 : 1;
  });

  const hunksById = new Map<string, InlineDiffHunk>();
  let totalAdded = 0;
  let totalDeleted = 0;
  for (const h of hunks) {
    hunksById.set(h.id, h);
    totalAdded += h.addedCount;
    totalDeleted += h.deletedCount;
  }

  return {
    hunks,
    hunksById,
    markersByLine,
    totalAdded,
    totalDeleted,
  };
}

/**
 * Finds the next or previous hunk relative to `currentHunkId` (or `currentLine`
 * when no hunk is active), wrapping around at the ends of the file.
 */
export function findAdjacentHunk(
  hunks: readonly InlineDiffHunk[],
  currentHunkId: string | null,
  currentLine: number,
  direction: 1 | -1,
): InlineDiffHunk | null {
  if (hunks.length === 0) return null;
  if (currentHunkId) {
    const idx = hunks.findIndex((h) => h.id === currentHunkId);
    if (idx !== -1) {
      return hunks[(idx + direction + hunks.length) % hunks.length] ?? null;
    }
  }
  if (direction === 1) {
    return hunks.find((h) => h.anchorLine > currentLine) ?? hunks[0] ?? null;
  }
  for (let i = hunks.length - 1; i >= 0; i -= 1) {
    if (hunks[i].anchorLine < currentLine) return hunks[i];
  }
  return hunks[hunks.length - 1] ?? null;
}
