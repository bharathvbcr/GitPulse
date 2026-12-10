/**
 * Shared confirmation, dirty-worktree guard, restore execution, and undo toast
 * feedback for restoring a turn checkpoint (`refs/gitpulse/turns/*`).
 */
import { askConfirm } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { describeError } from "../ui/copy/describeFailure";
import {
  restoreTurnCheckpoint,
  type TurnCheckpointRestore,
  type TurnCheckpointSummary,
} from "./turnCheckpoints";

export type TurnRestoreOutcome =
  | { status: "restored"; result: TurnCheckpointRestore }
  | { status: "cancelled" }
  | { status: "error"; error: string };

export interface TurnRestoreDeps {
  confirm?: typeof askConfirm;
  restore?: typeof restoreTurnCheckpoint;
  refreshRepo?: (repoPath: string) => Promise<void> | void;
  notifySuccess?: (message: string, opSnapshotRef: string) => void;
  notifyError?: (message: string) => void;
}

/**
 * Matches the backend dirty-worktree refusal from `restore_turn_checkpoint`
 * (`src-tauri/src/engine/turn_checkpoint.rs`).
 */
export function isDirtyWorktreeRestoreError(err: unknown): boolean {
  const text =
    err instanceof Error
      ? err.message
      : typeof err === "string"
        ? err
        : typeof err === "object" && err !== null && "message" in err
          ? String((err as { message?: unknown }).message ?? "")
          : String(err ?? "");
  return /working tree (?:has uncommitted changes|became dirty before restore)|pass force=true to overwrite/i.test(
    text,
  );
}

/**
 * Confirms and restores a turn checkpoint into `repoPath`.
 *
 * Guardrail: never invokes `cmd_restore_turn_checkpoint` with `force: true`
 * until a first attempt with `force: false` reports a dirty worktree AND the
 * user explicitly confirms overwriting uncommitted edits.
 */
export async function confirmAndRestoreTurnCheckpoint(
  repoPath: string,
  target: Pick<TurnCheckpointSummary, "id" | "ref_name" | "label"> & { commit?: string },
  deps: TurnRestoreDeps = {},
): Promise<TurnRestoreOutcome> {
  const confirm = deps.confirm ?? askConfirm;
  const restore = deps.restore ?? restoreTurnCheckpoint;
  const displayName = target.label?.trim() || target.id;

  const proceed = await confirm({
    title: "Restore turn checkpoint?",
    message:
      `Restore tracked files in this worktree to "${displayName}" (${target.ref_name})?\n\n` +
      `HEAD stays on its current branch, and a pre-restore undo snapshot will be saved under refs/gitpulse/ops/.`,
    confirmLabel: "Restore checkpoint",
  });
  if (!proceed) return { status: "cancelled" };

  let result: TurnCheckpointRestore;
  try {
    result = await restore(repoPath, target.ref_name, { force: false });
  } catch (err: unknown) {
    if (!isDirtyWorktreeRestoreError(err)) {
      const message = describeError(err, "history");
      (deps.notifyError ?? ((msg) => toastStore.error(msg)))(message);
      return { status: "error", error: message };
    }

    const forceConfirmed = await confirm({
      title: "Overwrite uncommitted changes?",
      message:
        `This worktree has uncommitted changes that would be overwritten by restoring "${displayName}".\n\n` +
        `A pre-restore undo snapshot will still be recorded before overwriting. Continue with force restore?`,
      confirmLabel: "Overwrite & restore",
      destructive: true,
    });
    if (!forceConfirmed) return { status: "cancelled" };

    try {
      result = await restore(repoPath, target.ref_name, { force: true });
    } catch (forceErr: unknown) {
      const message = describeError(forceErr, "history");
      (deps.notifyError ?? ((msg) => toastStore.error(msg)))(message);
      return { status: "error", error: message };
    }
  }

  try {
    await deps.refreshRepo?.(repoPath);
  } catch {
    // Restore already succeeded; refresh errors are handled by repoStore.
  }

  const toastMessage = `Restored "${displayName}". Undo snapshot: ${result.op_snapshot_ref}`;
  if (deps.notifySuccess) {
    deps.notifySuccess(toastMessage, result.op_snapshot_ref);
  } else {
    toastStore.success(
      toastMessage,
      {
        label: "Copy snapshot ref",
        onClick: async () => {
          try {
            await navigator.clipboard?.writeText(result.op_snapshot_ref);
          } catch {
            // Clipboard may be unavailable in headless contexts.
          }
        },
      },
      12_000,
    );
  }

  return { status: "restored", result };
}
