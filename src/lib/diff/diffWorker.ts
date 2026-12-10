/**
 * Web Worker for off-main-thread diff parsing, outline generation and split-row
 * alignment for `DiffViewer`.
 *
 * Pure computation helpers are exported so `diffWorkerClient.ts` can fall back
 * to the exact same logic synchronously in test/SSR environments where Web
 * Workers are unavailable.
 */

import { buildOutline, type DiffOutline } from "./outline";
import { buildSplitRows, lineTones, splitTones, type SplitModel } from "./rowModel";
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

export type DiffWorkerRequest = { id: number; kind: "parseDiff"; raw: string; maxLines: number };

export type DiffWorkerResponse =
  | { id: number; kind: "parseDiff"; ok: true; result: ParsedDiffDocument }
  | { id: number; kind: "parseDiff"; ok: false; error: string };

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
      const result = computeDiffDocument(req.raw, req.maxLines);
      const transfers: Transferable[] = [
        result.splitModel.lineToRow.buffer,
        result.unifiedTones.buffer,
        result.splitToneList.buffer,
      ];
      workerScope.postMessage({ id: req.id, kind: "parseDiff", ok: true, result }, transfers);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      workerScope.postMessage({ id: req.id, kind: req.kind, ok: false, error: message });
    }
  };
}
