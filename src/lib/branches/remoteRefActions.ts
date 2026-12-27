// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a branch's or tag's menu does about its remote: which remote branch a
 * branch tracks, removing one branch from a remote, and putting one tag on a
 * remote or taking it off.
 *
 * Each names its repository before any prompt (`captureTarget`), so a tab
 * switch while a dialog is open cannot redirect the change.
 */
import { get } from "svelte/store";
import { repoStore, type BranchInfo, type TagInfo } from "../stores/repoStore";
import { askConfirm, askText } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { reportFailure } from "../stores/mutationOutcome";
import { describeError } from "../ui/copy/describeFailure";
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

/**
 * The remote a tag action goes to: the only one, or the one the person names.
 * Null when they cancel, or when there is none or the list could not be read,
 * which is said here.
 */
async function askTagRemote(title: string, what: string): Promise<string | null> {
  let names: string[];
  let preferred: string | undefined;
  try {
    const { remotes } = await repoStore.listRemotes();
    names = remotes.map((r) => r.name);
    preferred = remotes.find((r) => r.is_default)?.name;
  } catch (err) {
    toastStore.error(`Couldn't list the remotes. ${describeError(err, "repo")}`);
    return null;
  }
  if (names.length === 0) {
    toastStore.info("This repository has no remotes. Add a remote first.");
    return null;
  }
  if (names.length === 1) return names[0];
  const answer = await askText({
    title,
    message: `${what} which remote? (${names.join(", ")})`,
    placeholder: preferred ?? names[0],
    initialValue: preferred ?? "",
    confirmLabel: "Next",
    validate: (value) => (names.includes(value.trim()) ? null : `Enter one of: ${names.join(", ")}.`),
  });
  return answer?.trim() || null;
}

/**
 * Pushes one tag after a confirmation naming the remote. The store runs the
 * secret scan on what it would send, and offers "Push anyway" on a refusal.
 */
export async function pushTag(tag: TagInfo): Promise<boolean> {
  const target = repoStore.captureTarget();
  const remote = await askTagRemote("Push tag", `Push tag "${tag.name}" to`);
  if (!remote) return false;
  const confirmed = await askConfirm({
    title: "Push tag?",
    message: `Push tag "${tag.name}" to ${remote}? Commits it points at that ${remote} does not have yet are sent with it.`,
    confirmLabel: "Push tag",
  });
  if (!confirmed) return false;
  const outcome = await repoStore.pushTag(remote, tag.name, target);
  if (!reportFailure(outcome, "Couldn't push the tag")) return false;
  toastStore.success(`Pushed tag "${tag.name}" to ${remote}`);
  return true;
}

/** Deletes one tag from a remote after a confirmation naming both. The local tag stays. */
export async function deleteRemoteTag(tag: TagInfo): Promise<boolean> {
  const target = repoStore.captureTarget();
  const remote = await askTagRemote("Delete remote tag", `Delete tag "${tag.name}" from`);
  if (!remote) return false;
  const confirmed = await askConfirm({
    title: "Delete remote tag?",
    message: `Delete tag "${tag.name}" from ${remote}? A release published from it loses its tag. Your local tag is not deleted.`,
    confirmLabel: "Delete from remote",
    destructive: true,
  });
  if (!confirmed) return false;
  const outcome = await repoStore.deleteRemoteTag(remote, tag.name, target);
  if (!reportFailure(outcome, "Couldn't delete the remote tag")) return false;
  toastStore.success(`Deleted tag "${tag.name}" from ${remote}`);
  return true;
}
