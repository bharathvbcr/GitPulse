// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import { repoStore, type MutationTarget } from "../stores/repoStore";
import { askConfirm, askText } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { formatError } from "../ui/formatError";
import { plural, shortHash } from "../format";
import { describeResetPreview } from "./resetPreview";
import { historySelectionLabel } from "../views/historyList";
import { RestoreNeedsConfirmation, type RestoreLoss } from "../repos/storeTypes";
import { notifyCommitNoteChanged } from "../diff/commitHover";
import type { CommitNote } from "../diff/compareTypes";
import type { CommitDetails } from "../stores/graphStore";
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
 * Announces a completed branch force-move and offers an Undo action that
 * repoints the branch back to its previous tip SHA in the captured repository.
 */
export function offerForceMoveUndo(
  branchName: string,
  previousTip: string | undefined,
  destination: string,
  target: MutationTarget | null,
): void {
  const destLabel = /^[0-9a-f]{12,64}$/i.test(destination) ? shortHash(destination) : destination;
  const message = `Moved branch "${branchName}" to ${destLabel}`;
  if (!previousTip) {
    toastStore.success(message);
    return;
  }
  let running = false;
  const id = toastStore.action(message, "Undo", async () => {
    if (running) return false;
    running = true;
    try {
      const outcome = await repoStore.forceMoveBranch(branchName, previousTip, target);
      if (outcome.ok) {
        toastStore.success(`Restored branch "${branchName}" to ${shortHash(previousTip)}`);
        return true;
      }
      reportFailure(outcome, "Couldn't undo the branch move");
      toastStore.restart(id);
      return false;
    } finally {
      running = false;
    }
  });
}

/**
 * Force-moves an unchecked-out local branch to `commitId` (`git branch -f`).
 *
 * Captures the active repository target before any prompt so a tab switch
 * cannot redirect the write, prompts for a local non-current branch, confirms
 * the pointer rewrite, invokes `repoStore.forceMoveBranch`, and offers an undo
 * toast that repoints the branch to its returned previous tip SHA.
 */
export async function forceMoveBranchTo(commitId: string, label?: string): Promise<boolean> {
  if (!commitId) return false;
  const target = repoStore.captureTarget();
  const branches = get(repoStore).branches;
  const localMovable = branches.filter((b) => !b.is_remote && !b.is_current);
  if (localMovable.length === 0) {
    toastStore.info("No unchecked-out local branches to move.");
    return false;
  }
  const currentNames = new Set(
    branches.filter((b) => !b.is_remote && b.is_current).map((b) => b.name),
  );
  const movableNames = new Set(localMovable.map((b) => b.name));
  const previewNames = localMovable.slice(0, 6).map((b) => b.name).join(", ");
  const suffix = localMovable.length > 6 ? `, +${localMovable.length - 6} more` : "";
  const chosen = await askText({
    title: "Move Branch Here",
    message:
      `Move a local branch to ${shortHash(commitId, 8)}${label ? ` (${label})` : ""}.\n` +
      `Available: ${previewNames}${suffix}`,
    placeholder: localMovable[0].name,
    initialValue: localMovable.length === 1 ? localMovable[0].name : "",
    confirmLabel: "Next",
    validate: (value) => {
      const trimmed = value.trim();
      if (!trimmed) return "Enter a local branch name.";
      if (currentNames.has(trimmed)) {
        return "Use Reset Branch Here to move the checked-out branch.";
      }
      if (!movableNames.has(trimmed)) {
        return `Branch "${trimmed}" is not an unchecked-out local branch.`;
      }
      return null;
    },
  });
  const branchName = chosen?.trim();
  if (!branchName) return false;
  const confirmed = await askConfirm({
    title: "Move branch pointer?",
    message: `Force-move "${branchName}" to ${shortHash(commitId, 8)}${label ? ` (${label})` : ""}? Commits unique to "${branchName}" may become unreachable until undone.`,
    confirmLabel: "Move branch",
    destructive: true,
  });
  if (!confirmed) return false;
  const outcome = await repoStore.forceMoveBranch(branchName, commitId, target);
  if (!reportFailure(outcome, "Couldn't move the branch")) return false;
  offerForceMoveUndo(branchName, outcome.output, commitId, target);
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

/**
 * Cherry-picks or reverts one commit on the current branch.
 *
 * Git replays a merge commit only against a named parent, so for a merge this
 * asks which. The parents are read from the repository: a graph row's are the
 * nearest commits its filter kept, and a reflog row has none. When that read
 * fails the commit is replayed as asked and git says what is wrong with it.
 * Resolves true when the commit was replayed.
 */
export async function replayCommit(
  action: "cherry-pick" | "revert",
  commitId: string,
  recordOrigin = false,
): Promise<boolean> {
  const repo = get(repoStore).currentPath;
  if (!repo || !commitId) return false;
  const target = repoStore.captureTarget();
  let parents: string[] = [];
  try {
    const details = await invoke<CommitDetails>("cmd_get_commit_details", {
      repoPath: repo,
      commitId,
    });
    parents = details.parent_ids;
  } catch {
    // Git refuses a merge replayed without a parent, and names it.
  }
  let mainline: number | undefined;
  if (parents.length > 1) {
    const answer = await askText({
      title: action === "revert" ? "Revert Merge Commit" : "Cherry-pick Merge Commit",
      message:
        `${shortHash(commitId, 8)} is a merge. ` +
        (action === "revert"
          ? "Which parent's side stays? What the merge added to that side is undone.\n"
          : "Which parent is it compared with? What the merge added to that side is applied.\n") +
        parents
          .map((id, i) => `${i + 1}. ${shortHash(id, 8)}${i === 0 ? " (the branch it was merged into)" : ""}`)
          .join("\n"),
      placeholder: "1",
      initialValue: "1",
      confirmLabel: action === "revert" ? "Revert" : "Cherry-pick",
      validate: (value) =>
        parents.some((_, i) => String(i + 1) === value.trim())
          ? null
          : `Enter a number from 1 to ${parents.length}.`,
    });
    if (answer === null) return false;
    mainline = Number(answer.trim());
  }
  const outcome =
    action === "revert"
      ? await repoStore.revertCommits([commitId], false, mainline, target)
      : await repoStore.cherryPick([commitId], false, recordOrigin, mainline, target);
  return reportFailure(
    outcome,
    action === "revert" ? "Couldn't revert the commit" : "Couldn't cherry-pick the commit",
  );
}

/**
 * Starts a bisect from `commitId`, a commit that did not have the problem yet.
 * Asks which later commit has it, the checked-out one unless something else is
 * typed. Git then checks out a commit to test, and the bar that shows a parked
 * operation takes the answers. Resolves true when the bisect started.
 */
export async function startBisectFrom(commitId: string, label?: string): Promise<boolean> {
  if (!commitId) return false;
  const target = repoStore.captureTarget();
  const bad = await askText({
    title: "Start Bisect From Here",
    message:
      `Finds the commit that introduced a problem. ${shortHash(commitId, 8)}${label ? ` (${label})` : ""} is taken as a commit without it.\n` +
      "Which later commit, branch or tag has the problem? Git then checks out commits between the two for you to test.",
    placeholder: "HEAD",
    initialValue: "HEAD",
    confirmLabel: "Start Bisect",
    validate: (value) => (value.trim() ? null : "Enter a commit, branch or tag."),
  });
  const revision = bad?.trim();
  if (!revision) return false;
  const outcome = await repoStore.bisectStart(revision, commitId, target);
  if (!reportFailure(outcome, "Couldn't start the bisect")) return false;
  // Git's own first line: how many commits are left to test, or, when nothing
  // lies between the two, which commit it is.
  toastStore.info(outcome.output?.trim().split("\n")[0] || "Bisect started");
  return true;
}

/**
 * What a person reads before a file that is there now is overwritten. Words
 * only: what is at the path was found by the backend.
 */
export function restoreLossMessage(filePath: string, loss: RestoreLoss, version: string): string {
  const said: string[] = [];
  if (loss.path !== filePath) said.push(`On this disk, ${filePath} is the file ${loss.path}.`);
  if (loss.ignored) {
    said.push(`Git ignores ${loss.path} and has no copy of the current version.`);
  } else if (!loss.tracked) {
    said.push(`${loss.path} isn't tracked, so Git has no copy of the current version.`);
  } else if (!loss.saved) {
    said.push(`${loss.path} has uncommitted changes.`);
  }
  said.push(`Restoring the version ${version} overwrites it. This cannot be undone.`);
  return said.join(" ");
}

/**
 * Restores one file from `commitId` (or from before it, with `parent`).
 *
 * The target repository is captured before anything is awaited, so a tab
 * switch cannot redirect the write. The backend looks at the path itself, and
 * restores nothing until what it found there has been confirmed; if that
 * changed while the question was open, it is asked again. Resolves true when
 * the file was restored.
 */
export async function restoreFileFromCommitAction(
  commitId: string,
  filePath: string,
  parent: boolean = false,
): Promise<boolean> {
  if (!commitId || !filePath) return false;
  const target = repoStore.captureTarget();
  let outcome = await repoStore.restoreFileFromCommit(commitId, filePath, parent, target);
  while (!outcome.ok && outcome.cause instanceof RestoreNeedsConfirmation) {
    const { loss } = outcome.cause;
    const confirmed = await askConfirm({
      title: "Overwrite this file?",
      message: restoreLossMessage(
        filePath,
        loss,
        `${parent ? "before" : "at"} ${shortHash(commitId, 8)}`,
      ),
      confirmLabel: "Restore file",
      destructive: true,
    });
    if (!confirmed) return false;
    outcome = await repoStore.restoreFileFromCommit(
      commitId,
      filePath,
      parent,
      target,
      loss.token,
    );
  }
  if (!reportFailure(outcome, "Couldn't restore the file")) return false;
  toastStore.success(
    parent
      ? `Restored ${filePath} from before ${shortHash(commitId)}`
      : `Restored ${filePath} from ${shortHash(commitId)}`,
  );
  return true;
}

/**
 * Adds, edits, or removes the plain Git commit note on `commitId`.
 *
 * Captures the active repository target before any prompt, preloads the
 * existing note via `cmd_get_commit_notes`, opens a multi-line prompt dialog,
 * writes via `repoStore.setCommitNote` (or removes via
 * `repoStore.removeCommitNote` when the submitted text is empty or
 * whitespace-only), and invalidates the commit hover cache immediately.
 */
export async function editCommitNote(commitId: string, label?: string): Promise<boolean> {
  const repo = get(repoStore).currentPath;
  if (!repo || !commitId) return false;
  const target = repoStore.captureTarget();
  let existingNote: string | null = null;
  try {
    const notes = await invoke<CommitNote[]>("cmd_get_commit_notes", {
      repoPath: repo,
      commitIds: [commitId],
    });
    existingNote = notes[0]?.note ?? null;
  } catch (err) {
    toastStore.error(`Couldn't read the commit note: ${formatError(err)}`);
    return false;
  }
  if (repo !== get(repoStore).currentPath) return false;
  const answer = await askText({
    title: existingNote ? "Edit Commit Note" : "Add Commit Note",
    message: `Commit ${shortHash(commitId, 8)}${label ? ` (${label})` : ""}. Leave blank to remove the note.`,
    placeholder: "Write a Git note for this commit…",
    initialValue: existingNote ?? "",
    confirmLabel: "Save Note",
    multiline: true,
    rows: 5,
  });
  if (answer === null) return false;
  const targetRepo = target?.path ?? repo;
  if (answer.trim().length === 0) {
    const outcome = await repoStore.removeCommitNote(commitId, target);
    if (!reportFailure(outcome, "Couldn't remove the commit note")) return false;
    notifyCommitNoteChanged(targetRepo, commitId);
    toastStore.success(`Removed note from ${shortHash(commitId)}`);
    return true;
  }
  const outcome = await repoStore.setCommitNote(commitId, answer, target);
  if (!reportFailure(outcome, "Couldn't save the commit note")) return false;
  notifyCommitNoteChanged(targetRepo, commitId);
  toastStore.success(`Saved note on ${shortHash(commitId)}`);
  return true;
}

/**
 * Removes the plain Git commit note on `commitId` after confirmation and
 * invalidates the commit hover cache immediately.
 */
export async function removeCommitNote(commitId: string, label?: string): Promise<boolean> {
  const repo = get(repoStore).currentPath;
  if (!repo || !commitId) return false;
  const target = repoStore.captureTarget();
  const confirmed = await askConfirm({
    title: "Remove Commit Note?",
    message: `Remove the Git note on ${shortHash(commitId, 8)}${label ? ` (${label})` : ""}?`,
    confirmLabel: "Remove Note",
    destructive: true,
  });
  if (!confirmed) return false;
  const targetRepo = target?.path ?? repo;
  const outcome = await repoStore.removeCommitNote(commitId, target);
  if (!reportFailure(outcome, "Couldn't remove the commit note")) return false;
  notifyCommitNoteChanged(targetRepo, commitId);
  toastStore.success(`Removed note from ${shortHash(commitId)}`);
  return true;
}

/**
 * Builds a suggested archive stem (`<repo>-<ref>`) with path separators
 * replaced by `-` so branch names such as `feat/login` produce clean file
 * names and top-level archive folder prefixes.
 */
export function suggestedArchiveName(
  repoPath: string | null | undefined,
  refLabel: string,
): string {
  const sanitizedRef = refLabel.trim().replace(/[/\\:]+/g, "-");
  const normalizedPath = repoPath?.replace(/[/\\]+$/, "") ?? "";
  const repoName = normalizedPath
    ? normalizedPath.slice(Math.max(normalizedPath.lastIndexOf("/"), normalizedPath.lastIndexOf("\\")) + 1)
    : "";
  if (repoName && sanitizedRef) return `${repoName}-${sanitizedRef}`;
  return sanitizedRef || repoName || "archive";
}

/**
 * Exports a commit, branch, or tag as a `.zip` or `.tar.gz` archive via
 * `cmd_export_archive`.
 *
 * Captures the active repository before opening the native save panel so a tab
 * switch cannot redirect the export, shows progress feedback while `git archive`
 * runs, and surfaces success or error toasts (treating a cancelled dialog as a
 * silent no-op).
 */
export async function exportArchiveAction(
  rev: string,
  suggestedName?: string,
): Promise<boolean> {
  const trimmedRev = rev.trim();
  if (!trimmedRev) return false;
  const target = repoStore.captureTarget();
  const repoPath = target?.path ?? get(repoStore).currentPath;
  if (!repoPath) return false;
  const cleanSuggested = (
    suggestedName?.trim() || suggestedArchiveName(repoPath, trimmedRev)
  ).replace(/[/\\:]+/g, "-");
  const progressId = toastStore.info("Exporting archive…", undefined, 0);
  try {
    const savedName = await invoke<string | null>("cmd_export_archive", {
      repoPath,
      rev: trimmedRev,
      suggestedName: cleanSuggested,
    });
    if (savedName === null) return false;
    toastStore.success(`Exported archive ${savedName}`);
    return true;
  } catch (err) {
    toastStore.error(`Couldn't export archive: ${formatError(err)}`);
    return false;
  } finally {
    toastStore.dismiss(progressId);
  }
}
