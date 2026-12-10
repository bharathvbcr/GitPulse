import { get } from "svelte/store";
import { maviStore } from "../mavi/store.svelte";
import { askConfirm } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import {
  repoStore,
  type FileStatus,
  type MutationOutcome,
  type MutationTarget,
} from "../stores/repoStore";
import { hasUnstagedChanges } from "./fileStatus";

interface WorktreeSide {
  path: string;
  isStaged: boolean;
}

function worktreeSides(statuses: readonly FileStatus[]): WorktreeSide[] {
  return statuses.flatMap((file) =>
    file.is_staged && hasUnstagedChanges(file)
      ? [
          { path: file.path, isStaged: true },
          { path: file.path, isStaged: false },
        ]
      : [{ path: file.path, isStaged: file.is_staged }],
  );
}

export interface ConfirmDiscardOptions {
  /**
   * Pre-captured repository target (for example, from the Command Palette
   * snapshot). When omitted, the current repository target is captured before
   * the confirmation dialog opens.
   */
  target?: MutationTarget | null;
  /**
   * Explicit repository path to check for active Mavi agent edits. Defaults
   * to `target?.path ?? get(repoStore).currentPath`.
   */
  repoPath?: string | null;
}

/**
 * Guarded single-file discard shared across Explorer, Live Pulse, Git Sidebar,
 * Diff Viewer, Diff File Rail, and the Command Palette.
 *
 * Captures the repository target before opening the confirmation prompt so a
 * tab switch while the dialog is open cannot discard a file in another
 * repository, warns when an active Mavi thread is editing the file, invokes
 * `repoStore.discardChanges` (which routes through `cmd_discard_changes` and
 * backend path guards), reports any failure via `reportFailure`, and advances
 * or clears the open working-tree diff when the active file was discarded.
 */
export async function confirmAndDiscardFile(
  path: string,
  options?: ConfirmDiscardOptions,
): Promise<MutationOutcome> {
  // Capture the repository this file belongs to before opening the prompt.
  const target =
    options?.target !== undefined ? options.target : repoStore.captureTarget();
  const repoPath = options?.repoPath ?? target?.path ?? get(repoStore).currentPath;
  const agent = repoPath
    ? maviStore.touchedIn(repoPath).find((edit) => edit.path === path && edit.working)
    : undefined;

  const confirmed = await askConfirm({
    title: "Discard changes",
    message: agent
      ? `The Mavi thread "${agent.title}" is editing ${path} right now. Discard all uncommitted changes to it anyway? This cannot be undone, and the agent may write to it again.`
      : `Discard all uncommitted changes to ${path}? This cannot be undone.`,
    confirmLabel: "Discard changes",
    destructive: true,
  });
  if (!confirmed) return { ok: false };

  const before = get(repoStore);
  const wasViewingUnstagedTarget =
    before.selectionKind === "file" &&
    before.selectedCommitId === null &&
    !before.selectedIsStaged &&
    before.selectedFilePath === path;

  let nextCandidate: WorktreeSide | null = null;
  if (wasViewingUnstagedTarget) {
    const sidesBefore = worktreeSides(before.statuses);
    const idx = sidesBefore.findIndex((entry) => entry.path === path && !entry.isStaged);
    nextCandidate = idx >= 0 ? (sidesBefore[idx + 1] ?? sidesBefore[idx - 1] ?? null) : null;
  }

  const outcome = await repoStore.discardChanges(path, target);
  reportFailure(outcome, "Couldn't discard the changes");

  if (outcome.ok && wasViewingUnstagedTarget && repoStore.targetIsActive(target)) {
    const after = get(repoStore);
    const stillRemoved =
      after.selectionKind === "file" &&
      after.selectedCommitId === null &&
      !after.selectedIsStaged &&
      after.selectedFilePath === path &&
      !after.statuses.some((status) => status.path === path && hasUnstagedChanges(status));

    if (stillRemoved) {
      const sidesAfter = worktreeSides(after.statuses);
      const fallback =
        (nextCandidate
          ? sidesAfter.find(
              (entry) =>
                entry.path === nextCandidate.path &&
                entry.isStaged === nextCandidate.isStaged,
            )
          : undefined) ??
        sidesAfter[0] ??
        null;

      if (fallback) {
        void repoStore.selectFileDiff(fallback.path, fallback.isStaged);
      } else {
        repoStore.selectFilePath(null);
      }
    }
  }

  return outcome;
}
