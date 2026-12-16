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
import { askChoice, askConfirm, askText } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { formatError } from "../ui/formatError";
import { plural, shortHash } from "../format";
import { describeResetPreview } from "./resetPreview";
import { historySelectionLabel } from "../views/historyList";
import type { ResetPreview } from "./types";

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
 * Moves the current branch to `commitId` with `reset --keep`.
 *
 * The preview is read first so the confirmation names every commit the
 * branch would drop — and how many of them nothing else still reaches.
 * `--keep` never destroys uncommitted work: git refuses the reset when a
 * local change would be overwritten, and that refusal is what is shown. The
 * reset goes to the oid that was previewed, not to a name that could have
 * moved meanwhile. Resolves true when the branch moved.
 */
export async function resetKeepTo(commitId: string, label?: string): Promise<boolean> {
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
  const described = describeResetPreview(preview, label);
  const confirmed = await askConfirm({
    title: described.title,
    message: described.message,
    confirmLabel: "Reset",
    destructive: preview.leaving_total > 0,
  });
  if (!confirmed) return false;
  const outcome = await repoStore.resetTo("keep", preview.target, target);
  if (!reportFailure(outcome, "Couldn't reset")) return false;
  // HEAD moved, so every reflog selector shifted: the label the details pane
  // would put in the next prompt (`HEAD@{2}`) now names a different entry.
  historySelectionLabel.set(null);
  toastStore.success(
    `${preview.branch ?? "HEAD"} reset to ${shortHash(preview.target)}` +
      (preview.leaving_total > 0 ? ` — ${plural(preview.leaving_total, "commit")} left the branch` : ""),
  );
  return true;
}

export type ReplayAction = "cherry-pick" | "revert";

export interface ReplayCommitTarget {
  id: string;
  parent_ids?: string[];
}

export interface ReplayCommitOptions {
  noCommit?: boolean;
}

/**
 * Replays (`cherry-pick`) or inverts (`revert`) a commit onto the current branch.
 *
 * Non-merge commits run immediately in one click. Merge commits require git's
 * `-m <mainline>` parent number, so the active repository target is captured
 * before opening a parent selector (`askChoice` for 2-parent merges, `askText`
 * validated against `1..=parents.length` for octopus merges), and the replay is
 * aborted if the user cancels or switches repository tabs while the prompt is open.
 */
export async function replayCommit(
  action: ReplayAction,
  commit: ReplayCommitTarget,
  options: ReplayCommitOptions = {},
): Promise<boolean> {
  if (!commit.id) return false;
  const noCommit = options.noCommit ?? false;
  const parents = commit.parent_ids ?? [];
  const failureVerb = action === "cherry-pick" ? "Couldn't cherry-pick the commit" : "Couldn't revert the commit";

  if (parents.length <= 1) {
    const outcome =
      action === "cherry-pick"
        ? await repoStore.cherryPick([commit.id], noCommit)
        : await repoStore.revertCommits([commit.id], noCommit);
    return reportFailure(outcome, failureVerb);
  }

  const repo = get(repoStore).currentPath;
  if (!repo) return false;
  const target = repoStore.captureTarget();

  const title =
    action === "cherry-pick"
      ? noCommit
        ? "Cherry-pick Merge Without Committing"
        : "Cherry-pick Merge Commit"
      : noCommit
        ? "Revert Merge Without Committing"
        : "Revert Merge Commit";

  let mainline: number;
  if (parents.length === 2) {
    const [first, second] = parents;
    const choice = await askChoice({
      title,
      message:
        `Merge commit ${shortHash(commit.id, 8)} has 2 parents. Choose which parent to treat as the mainline:\n` +
        `1. ${shortHash(first, 8)} (first parent)\n` +
        `2. ${shortHash(second, 8)} (second parent)`,
      confirmLabel: `Parent 1 (${shortHash(first, 7)})`,
      alternateLabel: `Parent 2 (${shortHash(second, 7)})`,
    });
    if (choice === null) return false;
    mainline = choice === "confirm" ? 1 : 2;
  } else {
    const parentLines = parents
      .map((parentId, index) => `${index + 1}. ${shortHash(parentId, 8)}`)
      .join("\n");
    const answer = await askText({
      title,
      message:
        `Merge commit ${shortHash(commit.id, 8)} has ${parents.length} parents. ` +
        `Enter the mainline parent number (1–${parents.length}):\n${parentLines}`,
      placeholder: "1",
      initialValue: "1",
      confirmLabel: action === "cherry-pick" ? "Cherry-pick" : "Revert",
      validate: (value) => {
        const trimmed = value.trim();
        if (!/^\d+$/.test(trimmed)) {
          return `Enter a whole number between 1 and ${parents.length}.`;
        }
        const parsed = Number.parseInt(trimmed, 10);
        if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > parents.length) {
          return `Enter a parent number between 1 and ${parents.length}.`;
        }
        return null;
      },
    });
    if (answer === null) return false;
    const parsed = Number.parseInt(answer.trim(), 10);
    if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > parents.length) return false;
    mainline = parsed;
  }

  // Abort if the user switched repository tabs while the prompt was open.
  if (repo !== get(repoStore).currentPath) return false;

  const outcome =
    action === "cherry-pick"
      ? await repoStore.cherryPick([commit.id], noCommit, mainline, target)
      : await repoStore.revertCommits([commit.id], noCommit, mainline, target);
  return reportFailure(outcome, failureVerb);
}
