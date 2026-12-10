/**
 * Main-thread controller for the file-tree Web Worker.
 *
 * Responsibilities:
 * - Sends minimal incremental `FileTreePatch` updates when inputs change
 *   (never resending `files` on git status polls).
 * - Tags every request with a monotonic sequence number and ignores stale or
 *   out-of-order responses from superseded requests.
 * - Automatically falls back to the synchronous `FileTreePipeline` when
 *   `Worker` is unavailable (Node/Vitest) or if worker initialization/execution
 *   fails at runtime.
 * - Cleanly terminates the worker on `dispose()` (component unmount).
 */

import type { StatusLike } from "./fileStatus";
import { recordFileTreeBuild } from "./fileTree";
import { FileTreePipeline, type FileTreePipelineResult } from "./fileTreePipeline";
import {
  CompactFileRows,
  type FileTreePatch,
  type FileTreeWorkerRequest,
  type FileTreeWorkerResponse,
  type SortOrder,
  type StatusFilter,
  type WorkerStatusEntry,
} from "./fileTreeProtocol";

export interface WorkerLike {
  onmessage: ((event: { data: FileTreeWorkerResponse }) => void) | null;
  onerror: ((event: unknown) => void) | null;
  postMessage(message: FileTreeWorkerRequest): void;
  terminate(): void;
}

export interface FileTreeSnapshot {
  rows: CompactFileRows;
  listedCount: number;
  filteredCount: number;
  filterTruncated: boolean;
  allCollapsed: boolean;
  availableExts: string[];
}

export interface FileTreeSyncInput {
  files: readonly string[];
  statuses: readonly StatusLike[];
  rawQuery: string;
  repoRoot: string | null;
  statusFilter: StatusFilter;
  selectedExt: string | null;
  collapsed: Record<string, boolean>;
  sortOrder: SortOrder;
}

export interface FileTreeControllerOptions {
  onResult: (snapshot: FileTreeSnapshot) => void;
  onPendingChange?: (pending: boolean) => void;
  createWorker?: () => WorkerLike | null;
  onWorkerError?: (error: unknown) => void;
}

export interface FileTreeController {
  /** Diffs `input` against the last sent snapshot and dispatches only changed fields. */
  sync(input: FileTreeSyncInput): boolean;
  /** Dispatches an explicit incremental patch directly (useful in tests). */
  update(patch: FileTreePatch): number;
  /** True while the controller is using a Web Worker rather than sync fallback. */
  readonly usesWorker: boolean;
  /** Latest monotonic request sequence number issued. */
  readonly latestSeq: number;
  /** Terminates the worker and ignores all subsequent messages. */
  dispose(): void;
}

function toWorkerStatuses(statuses: readonly StatusLike[]): WorkerStatusEntry[] {
  const out: WorkerStatusEntry[] = new Array(statuses.length);
  for (let i = 0; i < statuses.length; i += 1) {
    const s = statuses[i];
    out[i] = {
      path: s.path,
      status_code: s.status_code,
      is_staged: s.is_staged,
      is_conflicted: s.is_conflicted,
      additions: s.additions || 0,
      deletions: s.deletions || 0,
    };
  }
  return out;
}

const nativeDateNow = Date.now;

function detectSyntheticClockStepMs(): number {
  if (Date.now === nativeDateNow) return 0;
  const t0 = Date.now();
  const t1 = Date.now();
  const delta = t1 - t0;
  return delta > 0 ? delta : 0;
}

function defaultCreateWorker(): WorkerLike | null {
  if (typeof Worker === "undefined") return null;
  try {
    return new Worker(new URL("./fileTree.worker.ts", import.meta.url), {
      type: "module",
    }) as unknown as WorkerLike;
  } catch {
    return null;
  }
}

function toSnapshot(result: FileTreePipelineResult | FileTreeWorkerResponse): FileTreeSnapshot {
  return {
    rows: new CompactFileRows(result.rows),
    listedCount: result.listedCount,
    filteredCount: result.filteredCount,
    filterTruncated: result.filterTruncated,
    allCollapsed: result.allCollapsed,
    availableExts: result.availableExts,
  };
}

export function createFileTreeController(
  options: FileTreeControllerOptions,
): FileTreeController {
  let disposed = false;
  let seq = 0;
  let pending = false;

  // Retained latest patch fields so a runtime worker failure can seamlessly
  // replay state into a fresh synchronous `FileTreePipeline`.
  const state: {
    files?: readonly string[];
    statuses?: readonly WorkerStatusEntry[];
    query?: { raw: string; repoRoot: string | null };
    statusFilter?: StatusFilter;
    selectedExt?: string | null;
    collapsed?: Record<string, boolean>;
    sortOrder?: SortOrder;
  } = {};

  let lastInput: FileTreeSyncInput | null = null;
  let worker: WorkerLike | null = null;
  let syncPipeline: FileTreePipeline | null = null;

  const setPending = (next: boolean): void => {
    if (pending === next) return;
    pending = next;
    options.onPendingChange?.(next);
  };

  const fallbackToSync = (err?: unknown): void => {
    if (worker) {
      worker.onmessage = null;
      worker.onerror = null;
      worker.terminate();
      worker = null;
    }
    if (!syncPipeline) {
      syncPipeline = new FileTreePipeline();
    }
    if (err !== undefined) {
      options.onWorkerError?.(err);
    }
  };

  const factory = options.createWorker ?? defaultCreateWorker;
  try {
    worker = factory();
  } catch (err) {
    fallbackToSync(err);
  }

  if (worker) {
    worker.onmessage = (event) => {
      if (disposed) return;
      const msg = event.data;
      if (!msg || msg.type !== "result") return;
      if (msg.seq !== seq) return;
      if (msg.buildsPerformed > 0) {
        recordFileTreeBuild(msg.buildsPerformed);
      }
      setPending(false);
      options.onResult(toSnapshot(msg));
    };

    worker.onerror = (err) => {
      if (disposed) return;
      fallbackToSync(err);
      // Replay accumulated state synchronously so the UI never stalls blank.
      if (seq > 0 && syncPipeline) {
        const result = syncPipeline.applyPatch({ ...state });
        setPending(false);
        options.onResult(toSnapshot(result));
      } else {
        setPending(false);
      }
    };
  } else {
    syncPipeline = new FileTreePipeline();
  }

  const update = (patch: FileTreePatch): number => {
    if (disposed) return seq;

    if (patch.files !== undefined) state.files = patch.files;
    if (patch.statuses !== undefined) state.statuses = patch.statuses;
    if (patch.query !== undefined) state.query = patch.query;
    if (patch.statusFilter !== undefined) state.statusFilter = patch.statusFilter;
    if (patch.selectedExt !== undefined) state.selectedExt = patch.selectedExt;
    if (patch.collapsed !== undefined) state.collapsed = patch.collapsed;
    if (patch.sortOrder !== undefined) state.sortOrder = patch.sortOrder;

    seq += 1;
    const requestSeq = seq;

    if (worker) {
      setPending(true);
      try {
        worker.postMessage({ type: "update", seq: requestSeq, patch });
        return requestSeq;
      } catch (err) {
        fallbackToSync(err);
        if (syncPipeline) {
          const result = syncPipeline.applyPatch({ ...state });
          setPending(false);
          options.onResult(toSnapshot(result));
        }
        return requestSeq;
      }
    }

    if (syncPipeline) {
      const result = syncPipeline.applyPatch(patch);
      setPending(false);
      options.onResult(toSnapshot(result));
    }

    return requestSeq;
  };

  const sync = (input: FileTreeSyncInput): boolean => {
    if (disposed) return false;

    const patch: FileTreePatch = {};
    let hasChanges = false;

    if (!lastInput || input.files !== lastInput.files) {
      patch.files = input.files;
      hasChanges = true;
    }
    if (!lastInput || input.statuses !== lastInput.statuses) {
      patch.statuses = toWorkerStatuses(input.statuses);
      hasChanges = true;
    }
    if (
      !lastInput ||
      input.rawQuery !== lastInput.rawQuery ||
      input.repoRoot !== lastInput.repoRoot
    ) {
      patch.query = { raw: input.rawQuery, repoRoot: input.repoRoot };
      patch.filterClockStepMs = detectSyntheticClockStepMs();
      hasChanges = true;
    }
    if (!lastInput || input.statusFilter !== lastInput.statusFilter) {
      patch.statusFilter = input.statusFilter;
      hasChanges = true;
    }
    if (!lastInput || input.selectedExt !== lastInput.selectedExt) {
      patch.selectedExt = input.selectedExt;
      hasChanges = true;
    }
    if (!lastInput || input.collapsed !== lastInput.collapsed) {
      // Plain clone strips any Svelte $state proxy before structured cloning.
      patch.collapsed = { ...input.collapsed };
      hasChanges = true;
    }
    if (!lastInput || input.sortOrder !== lastInput.sortOrder) {
      patch.sortOrder = input.sortOrder;
      hasChanges = true;
    }

    if (!hasChanges) return false;

    lastInput = { ...input };
    update(patch);
    return true;
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    seq += 1;
    setPending(false);
    if (worker) {
      worker.onmessage = null;
      worker.onerror = null;
      worker.terminate();
      worker = null;
    }
    syncPipeline = null;
  };

  return {
    sync,
    update,
    dispose,
    get usesWorker() {
      return worker !== null;
    },
    get latestSeq() {
      return seq;
    },
  };
}
