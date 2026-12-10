/**
 * Dedicated Web Worker entry point for the file explorer pipeline.
 *
 * Owns a single `FileTreePipeline` instance and transfers compact typed-array
 * row payloads back to the UI thread with zero-copy `ArrayBuffer` transfer.
 */

import { FileTreePipeline } from "./fileTreePipeline";
import type {
  FileTreeWorkerRequest,
  FileTreeWorkerResponse,
} from "./fileTreeProtocol";

export interface FileTreeWorkerScope {
  onmessage: ((event: { data: FileTreeWorkerRequest }) => void) | null;
  postMessage(message: FileTreeWorkerResponse, transfer: Transferable[]): void;
}

export function bindFileTreeWorker(
  scope: FileTreeWorkerScope,
  pipeline: FileTreePipeline = new FileTreePipeline(),
): void {
  scope.onmessage = (event) => {
    const request = event.data;
    if (!request || request.type !== "update") return;
    const result = pipeline.applyPatch(request.patch);
    const response: FileTreeWorkerResponse = {
      type: "result",
      seq: request.seq,
      rows: result.rows,
      listedCount: result.listedCount,
      filteredCount: result.filteredCount,
      filterTruncated: result.filterTruncated,
      allCollapsed: result.allCollapsed,
      availableExts: result.availableExts,
      buildsPerformed: result.buildsPerformed,
    };
    const transfer: Transferable[] = [
      result.rows.kinds.buffer as ArrayBuffer,
      result.rows.depths.buffer as ArrayBuffer,
      result.rows.pathOffsets.buffer as ArrayBuffer,
      result.rows.pathBytes.buffer as ArrayBuffer,
    ];
    scope.postMessage(response, transfer);
  };
}

// Auto-bind only inside a real Web Worker global scope (not when imported in Node/Vitest).
const maybeWorkerGlobal = globalThis as unknown as {
  self?: FileTreeWorkerScope & { document?: unknown };
  document?: unknown;
  postMessage?: unknown;
};

if (
  typeof maybeWorkerGlobal.document === "undefined" &&
  typeof maybeWorkerGlobal.postMessage === "function" &&
  maybeWorkerGlobal.self
) {
  bindFileTreeWorker(maybeWorkerGlobal.self);
}
