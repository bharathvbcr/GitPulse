import { get, writable } from "svelte/store";
import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import { reportPanelError } from "../diagnostics/report";
import { plural } from "../format";
import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";
import { describeFailure } from "../ui/copy/describeFailure";
import type {
  OpRefEntry,
  OpSnapshotList,
  OpSnapshotSummary,
  OpUndoOutcome,
  OpUndoPlan,
} from "./model";

export const OP_SNAPSHOT_LIST_LIMIT = 50;

export interface RepoOpUndoState {
  entries: OpSnapshotSummary[];
  total: number;
  truncated: boolean;
  loading: boolean;
  loaded: boolean;
  error: string | null;
  undoing: boolean;
  undoError: string | null;
  undoSuccess: string | null;
}

export interface OpUndoStoreState {
  byRepo: Record<string, RepoOpUndoState>;
  reviewOpen: boolean;
  reviewRepoPath: string | null;
}

export type OpUndoExecutionResult =
  | { ok: true; outcome: OpUndoOutcome; message: string }
  | { ok: false; error: string; isCasConflict: boolean };

export const EMPTY_REPO_OP_UNDO_STATE: RepoOpUndoState = Object.freeze({
  entries: [],
  total: 0,
  truncated: false,
  loading: false,
  loaded: false,
  error: null,
  undoing: false,
  undoError: null,
  undoSuccess: null,
});

export function diffRefStatus(entry: OpRefEntry): "unchanged" | "deleted" | "moved" {
  if (entry.current_oid === entry.oid) return "unchanged";
  if (entry.current_oid === null) return "deleted";
  return "moved";
}

export function changedRefCount(snap: OpSnapshotSummary): number {
  return snap.refs.filter((r) => r.current_oid !== r.oid).length;
}

/**
 * Returns the newest snapshot that actually differs from the current refs.
 * Snapshots whose recorded refs already match HEAD/branches are skipped so the
 * toolbar Undo button only activates when there is a meaningful rollback.
 */
export function latestRestorableSnapshot(
  entries: readonly OpSnapshotSummary[],
): OpSnapshotSummary | null {
  for (const snap of entries) {
    if (changedRefCount(snap) > 0) return snap;
  }
  return null;
}

/**
 * Builds the CAS undo plan sent to `cmd_undo_op_snapshot`. Every ref carries
 * the OID currently observed on disk so the Rust gate refuses to overwrite a
 * branch that moved concurrently since the user opened the review popover.
 */
export function buildOpUndoPlan(
  snap: OpSnapshotSummary,
  confirmDirty: boolean,
): OpUndoPlan {
  return {
    seq: snap.seq,
    expected_refs: snap.refs.map((r) => ({
      refname: r.refname,
      expected_oid: r.current_oid,
    })),
    confirm_dirty: confirmDirty,
  };
}

/**
 * Detects whether a `cmd_undo_op_snapshot` error was caused by a CAS
 * `expected_refs` mismatch (e.g. another process moved a branch).
 */
export function isCasConflictError(err: unknown): boolean {
  const raw =
    err instanceof Error
      ? err.message
      : typeof err === "string"
        ? err
        : JSON.stringify(err ?? "");
  const lower = raw.toLowerCase();
  return (
    lower.includes("expected_refs") ||
    lower.includes("expected oid") ||
    lower.includes("expected_oid") ||
    lower.includes("cas") ||
    lower.includes("moved since") ||
    lower.includes("changed since") ||
    lower.includes("concurrent") ||
    lower.includes("cannot lock ref") ||
    lower.includes("reference mismatch")
  );
}

type InvokeLike = typeof invoke;

/**
 * Shared reactive store for pre-operation Git snapshots (`refs/gitpulse/ops`)
 * keyed by repository path. Keeps the toolbar Undo popover and ReflogViewer
 * synchronized on the same snapshot cache and CAS restore flow.
 */
export function createOpUndoStore(invokeFn: InvokeLike = invoke) {
  const store = writable<OpUndoStoreState>({
    byRepo: {},
    reviewOpen: false,
    reviewRepoPath: null,
  });

  const inflightByRepo = new Map<string, AsyncGuard>();

  function getState(): OpUndoStoreState {
    return get(store);
  }

  function getRepoState(repoPath: string | null | undefined): RepoOpUndoState {
    if (!repoPath) return EMPTY_REPO_OP_UNDO_STATE;
    return get(store).byRepo[repoPath] ?? EMPTY_REPO_OP_UNDO_STATE;
  }

  function patchRepo(
    repoPath: string,
    patch: Partial<RepoOpUndoState> | ((prev: RepoOpUndoState) => RepoOpUndoState),
  ) {
    store.update((state) => {
      const prev = state.byRepo[repoPath] ?? EMPTY_REPO_OP_UNDO_STATE;
      const next = typeof patch === "function" ? patch(prev) : { ...prev, ...patch };
      return {
        ...state,
        byRepo: {
          ...state.byRepo,
          [repoPath]: next,
        },
      };
    });
  }

  function latestRestorable(repoPath: string | null | undefined): OpSnapshotSummary | null {
    return latestRestorableSnapshot(getRepoState(repoPath).entries);
  }

  async function load(
    repoPath: string,
    limit = OP_SNAPSHOT_LIST_LIMIT,
  ): Promise<OpSnapshotSummary[]> {
    if (!repoPath) return [];
    inflightByRepo.get(repoPath)?.cancel();
    const guard = createAsyncGuard();
    inflightByRepo.set(repoPath, guard);

    patchRepo(repoPath, { loading: true, error: null });

    try {
      const list = await invokeFn<OpSnapshotList>("cmd_list_op_snapshots", {
        repoPath,
        limit,
      });
      if (!guard.isLive()) return getRepoState(repoPath).entries;
      patchRepo(repoPath, {
        entries: list.entries,
        total: list.total,
        truncated: list.truncated,
        loading: false,
        loaded: true,
        error: null,
      });
      return list.entries;
    } catch (err) {
      if (!guard.isLive()) return getRepoState(repoPath).entries;
      const reported = reportPanelError("reflog", err);
      const message = `${describeFailure({ verb: "load", object: "agent operations" }, err).headline} ${reported}`;
      patchRepo(repoPath, {
        entries: [],
        total: 0,
        truncated: false,
        loading: false,
        loaded: true,
        error: message,
      });
      return [];
    } finally {
      if (inflightByRepo.get(repoPath) === guard) {
        inflightByRepo.delete(repoPath);
      }
    }
  }

  async function undo(
    repoPath: string,
    snap: OpSnapshotSummary,
    confirmDirty: boolean,
  ): Promise<OpUndoExecutionResult> {
    if (!repoPath) {
      return { ok: false, error: "No repository is open.", isCasConflict: false };
    }
    if (getRepoState(repoPath).undoing) {
      return { ok: false, error: "An undo operation is already in progress.", isCasConflict: false };
    }

    patchRepo(repoPath, {
      undoing: true,
      undoError: null,
      undoSuccess: null,
    });

    const plan = buildOpUndoPlan(snap, confirmDirty);
    try {
      const result = await invokeFn<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
        repoPath,
        plan,
      });
      const outcome = result.output;
      const message = `Restored ${plural(outcome.restored_refs, "reference", "references")} from snapshot #${outcome.seq}.`;
      patchRepo(repoPath, {
        undoing: false,
        undoError: null,
        undoSuccess: message,
      });
      await load(repoPath);
      return { ok: true, outcome, message };
    } catch (err) {
      const reported = reportPanelError("reflog", err);
      const isCasConflict = isCasConflictError(err);
      const error = `${describeFailure({ verb: "restore", object: "this snapshot" }, err).headline} ${reported}`;
      patchRepo(repoPath, {
        undoing: false,
        undoError: error,
        undoSuccess: null,
      });
      // Refresh snapshots on failure (especially CAS expected_refs conflicts)
      // so the review UI shows the latest ref OIDs instead of forcing a reset.
      void load(repoPath);
      return { ok: false, error, isCasConflict };
    }
  }

  function openReview(repoPath: string) {
    if (!repoPath) return;
    patchRepo(repoPath, { undoError: null, undoSuccess: null });
    store.update((state) => ({
      ...state,
      reviewOpen: true,
      reviewRepoPath: repoPath,
    }));
    void load(repoPath);
  }

  function triggerUndoOrReflog(
    repoPath: string,
    onNoSnapshot: () => void,
  ): boolean {
    if (!repoPath) return false;
    if (latestRestorable(repoPath)) {
      openReview(repoPath);
      return true;
    }
    onNoSnapshot();
    return false;
  }

  function closeReview() {
    store.update((state) => ({
      ...state,
      reviewOpen: false,
      reviewRepoPath: null,
    }));
  }

  function clearUndoFeedback(repoPath: string) {
    if (!repoPath) return;
    patchRepo(repoPath, { undoError: null, undoSuccess: null });
  }

  function cancelInflight(repoPath?: string) {
    if (repoPath) {
      inflightByRepo.get(repoPath)?.cancel();
      inflightByRepo.delete(repoPath);
      return;
    }
    for (const guard of inflightByRepo.values()) guard.cancel();
    inflightByRepo.clear();
  }

  function reset() {
    cancelInflight();
    store.set({
      byRepo: {},
      reviewOpen: false,
      reviewRepoPath: null,
    });
  }

  return {
    subscribe: store.subscribe,
    getState,
    getRepoState,
    latestRestorable,
    load,
    undo,
    openReview,
    triggerUndoOrReflog,
    closeReview,
    clearUndoFeedback,
    cancelInflight,
    reset,
  };
}

export const opUndoStore = createOpUndoStore(invoke);
