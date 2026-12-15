import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { askConfirm } from "../stores/modalStore";
import { describeFailure } from "../ui/copy/describeFailure";
import { plural } from "../format";
import type { OpSnapshotList, OpSnapshotSummary, OpUndoOutcome, OpUndoPlan } from "./model";

export interface UndoStackSummary {
  nextUndo: OpSnapshotSummary | null;
  nextRedo: OpSnapshotSummary | null;
}

/**
 * Mirrors Rust `resolve_undo_redo_stacks_locked` in `src-tauri/src/engine/git_writer.rs`.
 * Walks snapshots in ascending `seq` order so the UI's enabled/disabled state and tooltips
 * always match what `cmd_undo_latest_op_snapshot` and `cmd_redo_op_snapshot` will target.
 */
export function resolveUndoRedoStacks(entries: readonly OpSnapshotSummary[]): UndoStackSummary {
  const ascending = [...entries].sort((a, b) => a.seq - b.seq);
  const undoStack: OpSnapshotSummary[] = [];
  const redoStack: OpSnapshotSummary[] = [];

  for (const entry of ascending) {
    if (entry.kind === "undo") {
      if (entry.target_seq !== null) {
        const idx = undoStack.findIndex((item) => item.seq === entry.target_seq);
        if (idx >= 0) undoStack.splice(idx, 1);
      } else {
        undoStack.pop();
      }
      redoStack.push(entry);
    } else if (entry.target_seq !== null) {
      const idx = redoStack.findIndex((item) => item.seq === entry.target_seq);
      if (idx >= 0) redoStack.splice(idx, 1);
      undoStack.push(entry);
    } else {
      undoStack.push(entry);
      redoStack.length = 0;
    }
  }

  return {
    nextUndo: undoStack.length > 0 ? undoStack[undoStack.length - 1] : null,
    nextRedo: redoStack.length > 0 ? redoStack[redoStack.length - 1] : null,
  };
}

export function formatSnapshotActionLabel(snap: OpSnapshotSummary | null): string {
  if (!snap) return "";
  const cmd = snap.command.trim();
  if (cmd.startsWith("undo #") || cmd.startsWith("redo #")) {
    return cmd;
  }
  return cmd;
}

export function isDirtyWorktreeRefusal(err: unknown): boolean {
  const msg = String(err ?? "").toLowerCase();
  return (
    msg.includes("confirm_dirty") ||
    msg.includes("uncommitted changes") ||
    msg.includes("dirty working tree") ||
    msg.includes("working tree is dirty")
  );
}

export function isMovedRefRefusal(err: unknown): boolean {
  const msg = String(err ?? "").toLowerCase();
  return (
    msg.includes("moved") ||
    msg.includes("expected ") ||
    msg.includes("stale") ||
    msg.includes("cas")
  );
}

export interface UndoStoreState {
  repoPath: string | null;
  entries: OpSnapshotSummary[];
  total: number;
  loading: boolean;
  busy: boolean;
  nextUndo: OpSnapshotSummary | null;
  nextRedo: OpSnapshotSummary | null;
}

const INITIAL_STATE: UndoStoreState = {
  repoPath: null,
  entries: [],
  total: 0,
  loading: false,
  busy: false,
  nextUndo: null,
  nextRedo: null,
};

const LIST_LIMIT = 50;

function createUndoStore() {
  const store = writable<UndoStoreState>(INITIAL_STATE);
  let requestGen = 0;

  async function refresh(repoPath?: string | null): Promise<OpSnapshotSummary[]> {
    const repo = repoPath ?? get(repoStore).currentPath;
    const gen = ++requestGen;
    if (!repo) {
      store.set(INITIAL_STATE);
      return [];
    }
    store.update((s) => ({ ...s, repoPath: repo, loading: true }));
    try {
      const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
        repoPath: repo,
        limit: LIST_LIMIT,
      });
      if (gen !== requestGen) return list.entries;
      const { nextUndo, nextRedo } = resolveUndoRedoStacks(list.entries);
      store.update((s) => ({
        ...s,
        repoPath: repo,
        entries: list.entries,
        total: list.total,
        loading: false,
        nextUndo,
        nextRedo,
      }));
      return list.entries;
    } catch {
      if (gen === requestGen) {
        store.update((s) => ({ ...s, loading: false }));
      }
      return [];
    }
  }

  async function runStackCommand(direction: "undo" | "redo", repoPath?: string | null): Promise<boolean> {
    const repo = repoPath ?? get(repoStore).currentPath;
    if (!repo) return false;
    const current = get(store);
    if (current.busy) return false;

    const target = direction === "undo" ? current.nextUndo : current.nextRedo;
    const verb = direction === "undo" ? "Undo" : "Redo";
    const pastVerb = direction === "undo" ? "Undid" : "Redid";

    store.update((s) => ({ ...s, busy: true }));
    try {
      let confirmDirty = false;
      let retriedMoved = false;

      for (;;) {
        try {
          const result =
            direction === "undo"
              ? await invoke<Guarded<OpUndoOutcome>>("cmd_undo_latest_op_snapshot", {
                  repoPath: repo,
                  confirmDirty,
                })
              : await invoke<Guarded<OpUndoOutcome>>("cmd_redo_op_snapshot", {
                  repoPath: repo,
                  confirmDirty,
                });
          const outcome = result.output;
          const label = target ? formatSnapshotActionLabel(target) : `snapshot #${outcome.seq}`;
          toastStore.success(
            `${pastVerb} ${label} (${plural(outcome.restored_refs, "ref", "refs")} restored).`,
          );
          await Promise.all([refresh(repo), repoStore.refresh(repo)]);
          return true;
        } catch (err) {
          if (!confirmDirty && isDirtyWorktreeRefusal(err)) {
            const approved = await askConfirm({
              title: `${verb} with uncommitted changes?`,
              message:
                `The working tree has uncommitted changes that would be overwritten when restoring ${
                  target ? `"${formatSnapshotActionLabel(target)}"` : "this snapshot"
                }.\n\nContinue and overwrite uncommitted worktree changes?`,
              confirmLabel: `${verb} anyway`,
              cancelLabel: "Cancel",
              destructive: true,
            });
            if (approved) {
              confirmDirty = true;
              continue;
            }
            return false;
          }

          if (!retriedMoved && isMovedRefRefusal(err)) {
            const approved = await askConfirm({
              title: `References changed before ${verb.toLowerCase()}`,
              message:
                "One or more references moved since the snapshot list was loaded. Retry against the latest repository state?",
              confirmLabel: `Retry ${verb.toLowerCase()}`,
              cancelLabel: "Cancel",
              destructive: true,
            });
            if (approved) {
              retriedMoved = true;
              await refresh(repo);
              continue;
            }
            return false;
          }

          const errText = String(err ?? "");
          if (
            errText.toLowerCase().includes("nothing to undo") ||
            errText.toLowerCase().includes("nothing to redo")
          ) {
            toastStore.info(direction === "undo" ? "Nothing to undo." : "Nothing to redo.");
          } else {
            toastStore.error(
              describeFailure({ verb: verb.toLowerCase(), object: "the last Git operation" }, err).headline,
            );
          }
          await refresh(repo);
          return false;
        }
      }
    } finally {
      store.update((s) => ({ ...s, busy: false }));
    }
  }

  async function undoSnapshotWithConfirm(
    repoPath: string,
    snap: OpSnapshotSummary,
    initialConfirmDirty = false,
  ): Promise<OpUndoOutcome | null> {
    let confirmDirty = initialConfirmDirty;
    let activeSnap = snap;
    let retriedMoved = false;

    for (;;) {
      const plan: OpUndoPlan = {
        seq: activeSnap.seq,
        expected_refs: activeSnap.refs.map((r) => ({
          refname: r.refname,
          expected_oid: r.current_oid,
        })),
        confirm_dirty: confirmDirty,
      };
      try {
        const result = await invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
          repoPath,
          plan,
        });
        await refresh(repoPath);
        return result.output;
      } catch (err) {
        if (!confirmDirty && isDirtyWorktreeRefusal(err)) {
          const approved = await askConfirm({
            title: `Restore snapshot #${activeSnap.seq} with uncommitted changes?`,
            message:
              `The working tree has uncommitted changes that would be overwritten when restoring "${activeSnap.command}".\n\nContinue and overwrite uncommitted worktree changes?`,
            confirmLabel: "Restore anyway",
            cancelLabel: "Cancel",
            destructive: true,
          });
          if (approved) {
            confirmDirty = true;
            continue;
          }
          return null;
        }
        if (!retriedMoved && isMovedRefRefusal(err)) {
          const approved = await askConfirm({
            title: `References changed since snapshot #${activeSnap.seq} was loaded`,
            message:
              "One or more references moved after this review opened. Reload current ref positions and retry restoring this snapshot?",
            confirmLabel: "Reload and restore",
            cancelLabel: "Cancel",
            destructive: true,
          });
          if (approved) {
            retriedMoved = true;
            const latest = await refresh(repoPath);
            const updated = latest.find((item) => item.seq === activeSnap.seq);
            if (updated) {
              activeSnap = updated;
              continue;
            }
          }
          return null;
        }
        throw err;
      }
    }
  }

  return {
    subscribe: store.subscribe,
    refresh,
    undoLatest: (repoPath?: string | null) => runStackCommand("undo", repoPath),
    redoLatest: (repoPath?: string | null) => runStackCommand("redo", repoPath),
    undoSnapshotWithConfirm,
  };
}

export const undoStore = createUndoStore();
