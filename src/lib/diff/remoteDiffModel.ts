// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure diff model, hunk context expansion, file-rail adapter, and bounded LRU
 * cache for rendering remote pull request files through the shared `DiffViewer`
 * primitives (`VirtualList`, `buildSplitRows`, `composeLineSpans`,
 * `stepUnviewedFile`).
 */

import type { FileRail, RailEntry } from "./fileRail";
import { diffSideGroup } from "./lineSelection";
import { parseHunkHeaderNumbers } from "./patchBuilder";
import type { ReviewCommentSide } from "./reviewComments";
import { buildSplitRows, type SplitModel } from "./rowModel";
import type { UnifiedDiffHunk, UnifiedPatchFile } from "./unifiedPatch";
import type { AnnotatedDiffLine } from "./wordDiff";

/** Lines revealed per click on an "Expand above" or "Expand below" hunk control. */
export const REMOTE_CONTEXT_EXPAND_STEP = 20;

/** Default cap on cached per-file parsed models / remote contents per PR view. */
export const DEFAULT_REMOTE_DIFF_CACHE_LIMIT = 64;

/**
 * Bounded least-recently-used cache used to cap in-memory parsed diffs and
 * fetched remote file contents when reviewing pull requests with hundreds of files.
 */
export class LruCache<K, V> {
  private readonly entries = new Map<K, V>();
  private readonly maxEntries: number;

  constructor(maxEntries = DEFAULT_REMOTE_DIFF_CACHE_LIMIT) {
    this.maxEntries = Math.max(1, Math.floor(maxEntries));
  }

  get size(): number {
    return this.entries.size;
  }

  has(key: K): boolean {
    return this.entries.has(key);
  }

  get(key: K): V | undefined {
    const value = this.entries.get(key);
    if (value === undefined) return undefined;
    this.entries.delete(key);
    this.entries.set(key, value);
    return value;
  }

  set(key: K, value: V): void {
    if (this.entries.has(key)) this.entries.delete(key);
    this.entries.set(key, value);
    while (this.entries.size > this.maxEntries) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.entries.delete(oldest);
    }
  }

  delete(key: K): void {
    this.entries.delete(key);
  }

  clear(): void {
    this.entries.clear();
  }
}

export interface RemoteHunkMeta {
  /** Stable key `${filePath}:${hunkIndex}` for expansion maps. */
  key: string;
  filePath: string;
  hunkIndex: number;
  /** First new-side line number currently visible in this hunk (after any above-expansion). */
  visibleNewStart: number;
  /** First old-side line number currently visible in this hunk. */
  visibleOldStart: number;
  /** Last new-side line number currently visible in this hunk (after any below-expansion). */
  visibleNewEnd: number;
  /** Last old-side line number currently visible in this hunk. */
  visibleOldEnd: number;
  /** Whether hidden lines exist above this hunk (between previous hunk end and this hunk start). */
  canExpandAbove: boolean;
  /** Whether hidden lines exist below this hunk (either before next hunk or EOF). */
  canExpandBelow: boolean;
  /** Index of the `hdr` row in `RemoteFileDiffModel.lines`. */
  headerRowIndex: number;
}

export interface RemoteFileDiffModel {
  filePath: string;
  lines: RemoteDiffLine[];
  split: SplitModel;
  hunks: RemoteHunkMeta[];
  /** Maps `headerRowIndex` -> `RemoteHunkMeta` for O(1) lookup during virtual rendering. */
  hunkByHeaderIndex: Map<number, RemoteHunkMeta>;
  /** Index of the trailing "expand below" synthetic meta row, if any. */
  trailingExpandByRowIndex: Map<number, RemoteHunkMeta>;
}

/** A row of the model. The extra fields are also on the split rows, which hold the same objects. */
export interface RemoteDiffLine extends AnnotatedDiffLine {
  /** On a code row: index of the hunk it belongs to or was revealed from. */
  hunk?: number;
  /** Read from the file, not part of the patch: GitHub takes no comment on it. */
  expanded?: boolean;
}

/** Counts the last old/new line number touched by a hunk. */
function hunkEndLines(hunk: UnifiedDiffHunk): { oldEnd: number; newEnd: number } {
  let oldEnd = hunk.oldStart - 1;
  let newEnd = hunk.newStart - 1;
  for (const line of hunk.lines) {
    if (line.oldLine !== null) oldEnd = line.oldLine;
    if (line.newLine !== null) newEnd = line.newLine;
  }
  return { oldEnd, newEnd };
}

/**
 * Whether the file can have lines the hunks do not show. A deleted file has
 * none at the head, and an added file's one hunk holds all of it, unless the
 * diff was cut before the number of lines its header announces.
 */
function hasHiddenLines(file: UnifiedPatchFile): boolean {
  // Line 0 in the new file: a deleted file, or one that was emptied.
  if (file.status === "deleted" || file.hunks[0]?.newStart === 0) return false;
  if (file.status !== "added" || file.hunks.length !== 1) return true;
  const [hunk] = file.hunks;
  const announced = parseHunkHeaderNumbers(hunk.header).new_lines;
  return hunk.newStart > 1 || hunk.lines.filter((line) => line.newLine !== null).length < announced;
}

/**
 * Splits a fetched remote file body into 0-indexed lines (stripping a single
 * trailing empty line produced by a final `\n`).
 */
export function splitRemoteFileLines(content: string): string[] {
  if (!content) return [];
  const lines = content.split(/\r?\n/);
  if (lines[lines.length - 1] === "") lines.pop();
  return lines;
}

/**
 * Builds the `AnnotatedDiffLine[]` and paired `SplitModel` for a single remote
 * pull request file, optionally splicing expanded context lines from
 * `remoteFileLines` above or below each hunk.
 *
 * Unlike `UnifiedPatchView`, this imposes NO 2,000-line cap and runs in O(N)
 * linear time so 10,000+ line diffs virtualize cleanly through `VirtualList`.
 */
export function buildRemoteFileDiffModel(
  file: UnifiedPatchFile,
  options: {
    remoteFileLines?: readonly string[];
    expandedAbove?: ReadonlyMap<string, number>;
    expandedBelow?: ReadonlyMap<string, number>;
  } = {},
): RemoteFileDiffModel {
  const { remoteFileLines, expandedAbove, expandedBelow } = options;
  const lines: RemoteDiffLine[] = [];
  const hunks: RemoteHunkMeta[] = [];
  const hunkByHeaderIndex = new Map<number, RemoteHunkMeta>();
  const trailingExpandByRowIndex = new Map<number, RemoteHunkMeta>();

  const expandable = hasHiddenLines(file);
  let prevNewEnd = 0;
  let prevOldEnd = 0;

  for (let hunkIdx = 0; hunkIdx < file.hunks.length; hunkIdx += 1) {
    const hunk = file.hunks[hunkIdx];
    const key = `${file.path}:${hunkIdx}`;
    const reqAbove = expandable ? Math.max(0, expandedAbove?.get(key) ?? 0) : 0;
    const reqBelow = expandable ? Math.max(0, expandedBelow?.get(key) ?? 0) : 0;

    const maxAbove = Math.max(0, hunk.newStart - 1 - prevNewEnd);
    const actualAbove = remoteFileLines ? Math.min(reqAbove, maxAbove) : 0;

    const visibleNewStart = hunk.newStart - actualAbove;
    const visibleOldStart = Math.max(1, hunk.oldStart - actualAbove);
    const canExpandAbove = expandable && visibleNewStart > prevNewEnd + 1;

    const headerRowIndex = lines.length;
    lines.push({
      type: "hdr",
      content: hunk.header,
    });

    // Context lines expanded above this hunk (from remote head file content).
    if (remoteFileLines && actualAbove > 0) {
      for (let offset = actualAbove; offset >= 1; offset -= 1) {
        const newNo = hunk.newStart - offset;
        const oldNo = hunk.oldStart - offset;
        const text = remoteFileLines[newNo - 1] ?? "";
        lines.push({
          type: "ctx",
          content: ` ${text}`,
          oldNo: oldNo > 0 ? oldNo : undefined,
          newNo,
          hunk: hunkIdx,
          expanded: true,
        });
      }
    }

    for (const line of hunk.lines) {
      if (line.kind === "add") {
        lines.push({
          type: "add",
          content: `+${line.text}`,
          newNo: line.newLine ?? undefined,
          hunk: hunkIdx,
        });
      } else if (line.kind === "del") {
        lines.push({
          type: "del",
          content: `-${line.text}`,
          oldNo: line.oldLine ?? undefined,
          hunk: hunkIdx,
        });
      } else if (line.kind === "meta") {
        lines.push({
          type: "meta",
          content: line.text,
        });
      } else {
        lines.push({
          type: "ctx",
          content: ` ${line.text}`,
          oldNo: line.oldLine ?? undefined,
          newNo: line.newLine ?? undefined,
          hunk: hunkIdx,
        });
      }
    }

    const { oldEnd, newEnd } = hunkEndLines(hunk);
    const nextHunk = file.hunks[hunkIdx + 1];
    const upperBoundNew = nextHunk
      ? nextHunk.newStart - 1
      : remoteFileLines
        ? remoteFileLines.length
        : newEnd + reqBelow;
    const maxBelow = Math.max(0, upperBoundNew - newEnd);
    const actualBelow = remoteFileLines ? Math.min(reqBelow, maxBelow) : 0;

    if (remoteFileLines && actualBelow > 0) {
      for (let offset = 1; offset <= actualBelow; offset += 1) {
        const newNo = newEnd + offset;
        const oldNo = oldEnd + offset;
        const text = remoteFileLines[newNo - 1] ?? "";
        lines.push({
          type: "ctx",
          content: ` ${text}`,
          oldNo: oldNo > 0 ? oldNo : undefined,
          newNo,
          hunk: hunkIdx,
          expanded: true,
        });
      }
    }

    const visibleNewEnd = newEnd + actualBelow;
    const visibleOldEnd = oldEnd + actualBelow;
    const canExpandBelow =
      expandable &&
      (nextHunk
        ? visibleNewEnd < nextHunk.newStart - 1
        : remoteFileLines
          ? visibleNewEnd < remoteFileLines.length
          : true);

    const meta: RemoteHunkMeta = {
      key,
      filePath: file.path,
      hunkIndex: hunkIdx,
      visibleNewStart,
      visibleOldStart,
      visibleNewEnd,
      visibleOldEnd,
      canExpandAbove,
      canExpandBelow,
      headerRowIndex,
    };
    hunks.push(meta);
    hunkByHeaderIndex.set(headerRowIndex, meta);

    // For the final hunk, emit a lightweight footer row so the reviewer can
    // expand lines below the last hunk to EOF.
    if (!nextHunk && canExpandBelow) {
      const footerIndex = lines.length;
      lines.push({
        type: "hdr",
        content: "",
      });
      trailingExpandByRowIndex.set(footerIndex, meta);
    }

    prevNewEnd = Math.max(prevNewEnd, visibleNewEnd);
    prevOldEnd = Math.max(prevOldEnd, visibleOldEnd);
  }

  // Silence unused variable lint if only new-side bounds are needed.
  void prevOldEnd;

  return {
    filePath: file.path,
    lines,
    split: buildSplitRows(lines),
    hunks,
    hunkByHeaderIndex,
    trailingExpandByRowIndex,
  };
}

/**
 * Adapts a remote pull request's file list into a `FileRail` so the shared
 * `stepUnviewedFile` helper (`]f` / `[f` / Next unviewed) works identically to
 * local `DiffViewer`.
 */
export function buildRemoteFileRail(files: readonly UnifiedPatchFile[]): FileRail {
  const entries: RailEntry[] = files.map((file) => ({
    path: file.path,
    statusCode:
      file.status === "added"
        ? "A"
        : file.status === "deleted"
          ? "D"
          : file.status === "renamed"
            ? "R"
            : "M",
    isStaged: false,
    additions: file.additions,
    deletions: file.deletions,
    oldPath: file.oldPath ?? undefined,
  }));
  return {
    source: "commit",
    entries,
    truncated: false,
    totalCount: entries.length,
  };
}

/**
 * The number GitHub knows a row by on one side of the diff, or 0 when the row
 * is not on that side. A context row has a number in both files, and they
 * differ below any earlier change, so the side decides which one is meant.
 * A revealed row is not in GitHub's diff at all.
 */
export function annotatedLineNumber(line: RemoteDiffLine, side: ReviewCommentSide): number {
  if (line.expanded) return 0;
  if (line.type !== "add" && line.type !== "del" && line.type !== "ctx") return 0;
  if (diffSideGroup(side) === "LEFT") return line.type === "add" ? 0 : (line.oldNo ?? 0);
  return line.type === "del" ? 0 : (line.newNo ?? 0);
}

/** The rows of `[startLine, endLine]` on one side, as the diff shows them. */
export function annotatedRangeSnippet(
  lines: readonly RemoteDiffLine[],
  side: ReviewCommentSide,
  startLine: number,
  endLine: number,
): string {
  return lines
    .filter((line) => {
      const number = annotatedLineNumber(line, side);
      return number > 0 && number >= startLine && number <= endLine;
    })
    .map((line) => line.content)
    .join("\n");
}

/**
 * The lines of a fetched file that context can be taken from, or why none can.
 * A file cut at the size cap would show its missing lines as blank ones.
 */
export function contextLinesOf(
  path: string,
  file: { content: string; is_binary: boolean; truncated: boolean },
): { lines: string[] } | { error: string } {
  if (file.is_binary) return { error: `${path} is binary and cannot expand text context.` };
  if (file.truncated) return { error: `${path} is too large to show more of its lines.` };
  return { lines: splitRemoteFileLines(file.content) };
}

/**
 * Moves the open review note's binding with its selection, and returns the key
 * whose stored note the box now holds. Only a note the box holds leaves its old
 * key, and lines with a note of their own are not bound until the selection
 * rests on them (`settledDraftNote`), so passing over them changes nothing.
 */
export function moveDraftNote(
  notes: { has(key: string): boolean; delete(key: string): unknown },
  prevKey: string | null,
  nextKey: string | null,
  loadedKey: string | null,
): string | null {
  if (prevKey === nextKey) return loadedKey;
  if (prevKey && loadedKey === prevKey && notes.has(prevKey)) notes.delete(prevKey);
  return nextKey && notes.has(nextKey) ? null : nextKey;
}

/** The note for lines that already had one: what is typed, what was stored, or both. */
export function settledDraftNote(typed: string, stored: string): string {
  if (!typed.trim()) return stored;
  return !stored || stored === typed ? typed : `${typed}\n\n${stored}`;
}
