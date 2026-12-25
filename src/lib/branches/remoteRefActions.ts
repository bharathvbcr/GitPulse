// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a branch's menu does about its remote: which remote branch it tracks,
 * and removing one branch from a remote.
 *
 * Each names its repository before any prompt (`captureTarget`), so a tab
 * switch while a dialog is open cannot redirect the change.
 */
import { get } from "svelte/store";
import { repoStore, type BranchInfo } from "../stores/repoStore";
import { askConfirm, askText } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { localNameFor } from "./groupBranches";
import { mergeRef } from "./mergeSelection";

/** The remote branches a local branch can track. A remote's HEAD is a pointer, not a branch. */
export function trackableBranches(branches: BranchInfo[]): BranchInfo[] {
  return branches.filter((b) => b.is_remote && b.remote_name && localNameFor(b) !== "HEAD");
}

/** Asks for one of the known remote branches and makes `branch` track it. */
export async function chooseUpstream(branch: BranchInfo): Promise<boolean> {
  const target = repoStore.captureTarget();
  const remotes = trackableBranches(get(repoStore).branches);
  if (remotes.length === 0) {
    toastStore.info("No remote branches to track. Fetch first, or push this branch to publish it.");
    return false;
  }
  const byName = new Map(remotes.map((b) => [b.name, b]));
  const twin = remotes.find((b) => localNameFor(b) === branch.name);
  const answer = await askText({
    title: "Set upstream",
    message: `Remote branch "${branch.name}" pulls from and is compared with.`,
    placeholder: twin?.name ?? remotes[0].name,
    initialValue: branch.upstream && byName.has(branch.upstream) ? branch.upstream : (twin?.name ?? ""),
    confirmLabel: "Set upstream",
    validate: (value) => {
      const name = value.trim();
      if (!name) return `Enter a remote branch, such as ${remotes[0].name}.`;
      return byName.has(name) ? null : `No remote branch named "${name}" has been fetched.`;
    },
  });
  const chosen = byName.get(answer?.trim() ?? "");
  if (!chosen) return false;
  const outcome = await repoStore.setUpstream(branch.name, mergeRef(chosen), target);
  if (!reportFailure(outcome, "Couldn't set the upstream")) return false;
  toastStore.success(`"${branch.name}" now tracks ${chosen.name}`);
  return true;
}

/** Stops `branch` tracking its upstream. Neither branch's commits change. */
export async function clearUpstream(branch: BranchInfo): Promise<boolean> {
  const outcome = await repoStore.setUpstream(branch.name, null, repoStore.captureTarget());
  if (!reportFailure(outcome, "Couldn't unset the upstream")) return false;
  toastStore.success(`"${branch.name}" no longer tracks ${branch.upstream ?? "a remote branch"}`);
  return true;
}

/**
 * Whether a remote row offers deletion: it belongs to a configured remote and
 * is not the default branch or a HEAD pointer. The backend refuses protected
 * and locked-in branches whatever this answers.
 */
export function canDeleteRemoteBranch(branch: BranchInfo): boolean {
  return branch.is_remote && !!branch.remote_name && !branch.is_default && localNameFor(branch) !== "HEAD";
}

/**
 * Deletes one branch from its remote, after a confirmation that names both.
 * Runs the branch cleanup's own delete for that one full ref, so the owner
 * check, branch protection, backup and ledger row are the same ones.
 */
export async function deleteRemoteBranch(branch: BranchInfo): Promise<boolean> {
  if (!canDeleteRemoteBranch(branch)) return false;
  const target = repoStore.captureTarget();
  const name = localNameFor(branch);
  const remote = branch.remote_name;
  const confirmed = await askConfirm({
    title: "Delete remote branch?",
    message:
      `Delete "${name}" from ${remote}? Everyone who uses ${remote} loses it, ` +
      "with any commits pushed there since your last fetch.\n\n" +
      "The commit you last fetched is saved to a branch backup first. Local branches are not changed.",
    confirmLabel: "Delete from remote",
    destructive: true,
  });
  if (!confirmed) return false;
  // `force` only spares the merge check that picks `-d` or `-D` for a local branch.
  const outcome = await repoStore.deadbranchClean([mergeRef(branch)], true, true, target);
  if (!reportFailure(outcome, "Couldn't delete the remote branch")) return false;
  const result = outcome.output;
  if (!result?.deleted.length) {
    const reason = result?.failed[0]?.[1] ?? `${branch.name} is no longer listed. Fetch, then look again.`;
    return reportFailure({ ok: false, error: reason }, "Couldn't delete the remote branch");
  }
  toastStore.success(`Deleted "${name}" from ${remote}`);
  return true;
}
