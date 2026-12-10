/**
 * Web Worker for off-main-thread diff parsing, outline generation, split-row
 * alignment, and unified patch preprocessing.
 *
 * Pure computation helpers are exported so `diffWorkerClient.ts` can fall back
 * to the exact same logic synchronously in test/SSR environments where Web
 * Workers are unavailable.
 */

import { buildOutline, type DiffOutline } from "./outline";
import { buildSplitRows, lineTones, splitTones, type SplitModel } from "./rowModel";
import {
  splitUnifiedPatch,
  type UnifiedDiffLine,
  type UnifiedPatchFile,
} from "./unifiedPatch";
import { parseUnifiedDiff, type AnnotatedDiffLine } from "./wordDiff";

export interface ParsedDiffDocument {
  allLineCount: number;
  cutByRenderer: boolean;
  lines: AnnotatedDiffLine[];
  outline: DiffOutline;
  splitModel: SplitModel;
  unifiedTones: Uint8Array;
  splitToneList: Uint8Array;
  contentLineCount: number;
  gutterDigits: number;
}

export interface PrecomputedPatchHunk {
  header: string;
  oldStart: number;
  newStart: number;
  /** 0-based line offset within the file, precomputed in O(L) to avoid O(H^2) slicing. */
  startLineOffset: number;
  lines: UnifiedDiffLine[];
}

export interface PrecomputedPatchFile extends Omit<UnifiedPatchFile, "hunks"> {
  totalLines: number;
  hunks: PrecomputedPatchHunk[];
}

export interface ParsedUnifiedPatchModel {
  files: PrecomputedPatchFile[];
  totalAdditions: number;
  totalDeletions: number;
}

export type DiffWorkerRequest =
  | { id: number; kind: "parseDiff"; raw: string; maxLines: number }
  | { id: number; kind: "parsePatch"; patch: string };

export type DiffWorkerResponse =
  | { id: number; kind: "parseDiff"; ok: true; result: ParsedDiffDocument }
  | { id: number; kind: "parsePatch"; ok: true; result: ParsedUnifiedPatchModel }
  | { id: number; kind: "parseDiff" | "parsePatch"; ok: false; error: string };

/**
 * Runs the full `DiffViewer` parsing pipeline: unified line parse, renderer cap,
 * file/hunk outline, side-by-side split alignment, minimap tones, and gutter width.
 */
export function computeDiffDocument(raw: string, maxLines: number): ParsedDiffDocument {
  const allLines = parseUnifiedDiff(raw);
  const allLineCount = allLines.length;
  const cutByRenderer = maxLines > 0 && allLineCount > maxLines;
  const lines = cutByRenderer ? allLines.slice(0, maxLines) : allLines;

  let contentLineCount = 0;
  let maxLineNo = 0;
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.type === "add" || line.type === "del" || line.type === "ctx") {
      contentLineCount += 1;
    }
    if (line.oldNo && line.oldNo > maxLineNo) maxLineNo = line.oldNo;
    if (line.newNo && line.newNo > maxLineNo) maxLineNo = line.newNo;
  }

  const outline = buildOutline(lines);
  const splitModel = buildSplitRows(lines);
  const unifiedTones = lineTones(lines);
  const splitToneList = splitTones(splitModel);
  const gutterDigits = Math.max(3, String(maxLineNo).length);

  return {
    allLineCount,
    cutByRenderer,
    lines,
    outline,
    splitModel,
    unifiedTones,
    splitToneList,
    contentLineCount,
    gutterDigits,
  };
}

/**
 * Parses a multi-file unified patch string and precomputes per-hunk line offsets
 * and file totals in a single linear pass.
 */
export function computeUnifiedPatchModel(patch: string): ParsedUnifiedPatchModel {
  const rawFiles = splitUnifiedPatch(patch);
  let totalAdditions = 0;
  let totalDeletions = 0;
  const files: PrecomputedPatchFile[] = new Array(rawFiles.length);

  for (let i = 0; i < rawFiles.length; i += 1) {
    const file = rawFiles[i];
    totalAdditions += file.additions;
    totalDeletions += file.deletions;

    let offset = 0;
    const hunks: PrecomputedPatchHunk[] = new Array(file.hunks.length);
    for (let h = 0; h < file.hunks.length; h += 1) {
      const hunk = file.hunks[h];
      hunks[h] = {
        header: hunk.header,
        oldStart: hunk.oldStart,
        newStart: hunk.newStart,
        startLineOffset: offset,
        lines: hunk.lines,
      };
      offset += hunk.lines.length;
    }

    files[i] = {
      path: file.path,
      oldPath: file.oldPath,
      status: file.status,
      additions: file.additions,
      deletions: file.deletions,
      binary: file.binary,
      totalLines: offset,
      hunks,
    };
  }

  return { files, totalAdditions, totalDeletions };
}

interface WorkerScopeLike {
  onmessage: ((event: MessageEvent<DiffWorkerRequest>) => void) | null;
  postMessage: (message: DiffWorkerResponse, transfer?: Transferable[]) => void;
}

// Attach message handler only when executing inside a Web Worker context.
const workerScope =
  typeof self !== "undefined" &&
  typeof (self as unknown as { Window?: unknown }).Window === "undefined" &&
  typeof (self as unknown as WorkerScopeLike).postMessage === "function"
    ? (self as unknown as WorkerScopeLike)
    : null;

if (workerScope) {
  workerScope.onmessage = (event: MessageEvent<DiffWorkerRequest>) => {
    const req = event.data;
    try {
      if (req.kind === "parseDiff") {
        const result = computeDiffDocument(req.raw, req.maxLines);
        const transfers: Transferable[] = [
          result.splitModel.lineToRow.buffer,
          result.unifiedTones.buffer,
          result.splitToneList.buffer,
        ];
        workerScope.postMessage({ id: req.id, kind: "parseDiff", ok: true, result }, transfers);
      } else {
        const result = computeUnifiedPatchModel(req.patch);
        workerScope.postMessage({ id: req.id, kind: "parsePatch", ok: true, result });
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      workerScope.postMessage({ id: req.id, kind: req.kind, ok: false, error: message });
    }
  };
}
