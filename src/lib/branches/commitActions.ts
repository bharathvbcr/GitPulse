/**
 * What can be done to the commit on screen: put a branch on it, or move the
 * current branch to it. One owner for both.
 *
 * They lived twice. The commit graph's row menu created a branch at a commit,
 * and HEAD moves had its own branch-here and reset-here buttons on every row.
 * Graph's three lists now share one details pane, so the actions sit there
 * (and in the row menu) and act on whichever commit the pane describes,
 * whichever list selected it.
 *
 * Both name their repository before any prompt (`captureTarget`), so a tab
 * switch while a dialog is open cannot redirect the change, and both report a
 * failure the store did not already surface.
 */
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { repoStore } from "../stores/repoStore";
import { graphStore } from "../stores/graphStore";
import {
  askConfirm,
  askReplayOptions,
  askSelect,
  askText,
  type ReplayAction,
  type ReplayParentOption,
  type SelectPromptOption,
} from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { formatError } from "../ui/formatError";
import { plural, shortHash } from "../format";
import { describeResetPreview } from "./resetPreview";
import { historySelectionLabel } from "../views/historyList";
import type { ResetPreview } from "./types";
import type { ResetMode } from "../repos/storeTypes";

export const RESET_MODE_OPTIONS: readonly SelectPromptOption[] = [
  {
    value: "soft",
    label: "Soft (--soft)",
    description: "Move branch pointer only; keep staged and working-tree changes.",
  },
  {
    value: "mixed",
    label: "Mixed (--mixed)",
    description: "Move branch pointer and unstage changes; keep working-tree edits.",
  },
  {
    value: "keep",
    label: "Keep (--keep)",
    description: "Move branch pointer and keep local edits; aborts if any local change would be overwritten.",
  },
  {
    value: "hard",
    label: "Hard (--hard)",
    description: "Move branch pointer and permanently discard all staged and working-tree changes.",
    destructive: true,
  },
];

function isResetMode(value: string): value is ResetMode {
  return value === "soft" || value === "mixed" || value === "keep" || value === "hard";
}

export interface ReplayCommitOptions {
  /** Commit parent OIDs in Git's 1-based order; more than one opens the mainline picker. */
  parentIds?: readonly string[];
  /** Optional commit summary displayed in the merge-commit options dialog. */
  summary?: string;
  /** Stage the replay without creating a commit (`--no-commit`). */
  noCommit?: boolean;
}

/**
 * Resolves 1-based parent entries for a merge commit, attaching the commit
 * summary when that parent is currently loaded in `graphStore.rows`.
 */
export function resolveReplayParents(parentIds: readonly string[]): ReplayParentOption[] {
  const rows = get(graphStore).rows;
  const summaries = new Map<string, string>();
  for (const row of rows) {
    if (row.summary) summaries.set(row.id, row.summary);
  }
  return parentIds.map((id, idx) => {
    const summary = summaries.get(id);
    return summary ? { index: idx + 1, id, summary } : { index: idx + 1, id };
  });
}

async function replayCommit(
  action: ReplayAction,
  commitId: string,
  options?: ReplayCommitOptions,
): Promise<boolean> {
  if (!commitId) return false;
  // Capture the repository before any dialog opens so a tab switch cannot redirect the write.
  const target = repoStore.captureTarget();
  const parentIds = options?.parentIds ?? [];
  let noCommit = options?.noCommit ?? false;
  let mainline: number | undefined;

  if (parentIds.length > 1) {
    const choice = await askReplayOptions({
      action,
      commitId,
      summary: options?.summary,
      parents: resolveReplayParents(parentIds),
      initialNoCommit: noCommit,
    });
    if (!choice) return false;
    mainline = choice.mainline;
    noCommit = choice.noCommit;
  }

  const outcome =
    action === "cherry-pick"
      ? await repoStore.cherryPick([commitId], noCommit, mainline, target)
      : await repoStore.revertCommits([commitId], noCommit, mainline, target);

  const fallback =
    action === "cherry-pick"
      ? "Couldn't cherry-pick the commit"
      : "Couldn't revert the commit";
  if (!reportFailure(outcome, fallback)) return false;

  const short = shortHash(commitId);
  if (action === "cherry-pick") {
    toastStore.success(
      noCommit
        ? `Staged cherry-pick of ${short} without committing`
        : `Cherry-picked ${short}`,
    );
  } else {
    toastStore.success(
      noCommit
        ? `Staged revert of ${short} without committing`
        : `Reverted ${short}`,
    );
  }
  return true;
}

/**
 * Cherry-picks `commitId` onto the current branch. Merge commits open the
 * mainline parent picker; ordinary commits execute immediately.
 */
export async function cherryPickCommit(
  commitId: string,
  options?: ReplayCommitOptions,
): Promise<boolean> {
  return replayCommit("cherry-pick", commitId, options);
}

/**
 * Reverts `commitId` on the current branch. Merge commits open the mainline
 * parent picker; ordinary commits execute immediately.
 */
export async function revertCommit(
  commitId: string,
  options?: ReplayCommitOptions,
): Promise<boolean> {
  return replayCommit("revert", commitId, options);
}

/**
 * A new branch at `commitId`. The non-destructive way back to a commit a
 * reset or amend left behind, and the plain way to start work from one.
 * Resolves true when the branch was created.
 */
export async function createBranchAt(commitId: string, label?: string): Promise<boolean> {
  if (!commitId) return false;
  const target = repoStore.captureTarget();
  const name = await askText({
    title: "Create Branch Here",
    message: `New branch at ${shortHash(commitId, 8)}${label ? ` (${label})` : ""}`,
    placeholder: "feat/new-branch",
    confirmLabel: "Create Branch",
  });
  const trimmed = name?.trim();
  if (!trimmed) return false;
  const outcome = await repoStore.createBranch(trimmed, commitId, target);
  if (!reportFailure(outcome, "Couldn't create the branch")) return false;
  toastStore.success(`Created branch "${trimmed}" at ${shortHash(commitId)}`);
  return true;
}

/**
 * Moves the current branch to `commitId` using the mode the user chooses
 * (`soft`, `mixed`, `keep` by default, or `hard`).
 *
 * The preview is read first so the dialog names every commit the branch would
 * drop — and how many of them nothing else still reaches. Choosing `hard`
 * requires an explicit destructive confirmation via `askConfirm` before
 * touching the working tree. The reset goes to the oid that was previewed,
 * not to a name that could have moved meanwhile. Resolves true when the
 * branch moved.
 */
export async function resetToCommit(commitId: string, label?: string): Promise<boolean> {
  const repo = get(repoStore).currentPath;
  if (!repo || !commitId) return false;
  const target = repoStore.captureTarget();
  let preview: ResetPreview;
  try {
    preview = await invoke<ResetPreview>("cmd_reset_preview", { repoPath: repo, target: commitId });
  } catch (err) {
    toastStore.error(`Couldn't preview the reset: ${formatError(err)}`);
    return false;
  }
  // The preview belongs to the repository it was read from.
  if (repo !== get(repoStore).currentPath) return false;
  const described = describeResetPreview(preview, label, null);
  const chosen = await askSelect({
    title: described.title,
    message: described.message,
    options: RESET_MODE_OPTIONS,
    initialValue: "keep",
    confirmLabel: "Reset",
    destructive: preview.leaving_total > 0,
  });
  if (!chosen || !isResetMode(chosen)) return false;
  if (chosen === "hard") {
    const hardConfirmed = await askConfirm({
      title: "Confirm Hard Reset",
      message: `Hard reset ${preview.branch ? `branch "${preview.branch}"` : "detached HEAD"} to ${shortHash(preview.target)}? All staged and working-tree changes will be permanently discarded and cannot be recovered.`,
      confirmLabel: "Discard changes & reset",
      destructive: true,
    });
    if (!hardConfirmed) return false;
  }
  const outcome = await repoStore.resetTo(chosen, preview.target, target);
  if (!reportFailure(outcome, "Couldn't reset")) return false;
  // HEAD moved, so every reflog selector shifted: the label the details pane
  // would put in the next prompt (`HEAD@{2}`) now names a different entry.
  historySelectionLabel.set(null);
  toastStore.success(
    `${preview.branch ?? "HEAD"} reset (${chosen}) to ${shortHash(preview.target)}` +
      (preview.leaving_total > 0 ? ` — ${plural(preview.leaving_total, "commit")} left the branch` : ""),
  );
  return true;
}
