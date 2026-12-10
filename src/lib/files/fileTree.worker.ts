/**
 * Dedicated Web Worker for large file tree builds and flattens.
 *
 * Retains the latest built `FileTree` in worker memory so subsequent folder
 * collapse/expand toggles only transfer the collapsed directory set and
 * re-flatten without rebuilding or cloning the full tree across the boundary.
 */

import {
  buildFileTree,
  flattenFileTree,
  type FileRow,
  type FileTree,
} from "./fileTree";

export type FileTreeWorkerRequest =
  | {
      type: "build";
      id: number;
      paths: readonly string[];
      collapsed: readonly string[];
    }
  | {
      type: "flatten";
      id: number;
      collapsed: readonly string[];
    };

export interface FileTreeWorkerResponse {
  type: "result";
  id: number;
  rows: FileRow[];
  /** Number of `buildFileTree` invocations performed for this message (1 for build, 0 for flatten). */
  builds: number;
}

/**
 * Stateful message handler for a single worker instance. Exported separately
 * from the `self.onmessage` binding so unit tests can exercise the exact worker
 * protocol and tree-retention logic directly in Node.
 */
export function createFileTreeWorkerHandler(): (
  request: FileTreeWorkerRequest,
) => FileTreeWorkerResponse {
  let currentTree: FileTree | null = null;

  return (request: FileTreeWorkerRequest): FileTreeWorkerResponse => {
    const collapsedSet = new Set(request.collapsed);
    if (request.type === "build") {
      currentTree = buildFileTree(request.paths);
      const rows = flattenFileTree(currentTree, (dirPath) => collapsedSet.has(dirPath));
      return { type: "result", id: request.id, rows, builds: 1 };
    }

    if (!currentTree) {
      return { type: "result", id: request.id, rows: [], builds: 0 };
    }
    const rows = flattenFileTree(currentTree, (dirPath) => collapsedSet.has(dirPath));
    return { type: "result", id: request.id, rows, builds: 0 };
  };
}

export interface WorkerScopeLike {
  onmessage: ((event: MessageEvent<FileTreeWorkerRequest>) => void) | null;
  postMessage(message: FileTreeWorkerResponse): void;
}

/** Wires a worker global scope to a fresh file-tree message handler. */
export function bindFileTreeWorkerScope(scope: WorkerScopeLike): void {
  const handleMessage = createFileTreeWorkerHandler();
  scope.onmessage = (event: MessageEvent<FileTreeWorkerRequest>) => {
    scope.postMessage(handleMessage(event.data));
  };
}

// Bind to the dedicated worker global only when running inside a Web Worker,
// not when imported into Node/Vitest or a main-thread window context.
if (
  typeof self !== "undefined" &&
  typeof (self as unknown as Partial<WorkerScopeLike>).postMessage === "function" &&
  typeof document === "undefined"
) {
  bindFileTreeWorkerScope(self as unknown as WorkerScopeLike);
}
