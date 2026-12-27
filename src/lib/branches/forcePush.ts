// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { askConfirm } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";
import type { BranchInfo } from "./types";

export type ForcePushBranch = Pick<
  BranchInfo,
  "name" | "is_remote" | "is_default" | "is_gone" | "upstream" | "behind_count"
>;

/** The one remote branch a forced push of a local branch replaces, or why there is none. */
export type ForcePushPlan =
  | { ok: true; remote: string; branch: string }
  | { ok: false; reason: string };

/**
 * The remote and branch are always both named: the backend vouches only for a
 * forced push that says exactly what it rewrites, and refuses a protected branch
 * whatever this answers. The default branch is refused here too, so nothing
 * offers a push that will not run.
 */
export function planForcePush(branch: ForcePushBranch | null | undefined): ForcePushPlan {
  if (!branch || branch.is_remote) return { ok: false, reason: "Check out a local branch first." };
  const { name, upstream } = branch;
  if (branch.is_default || name === "main" || name === "master") {
    return { ok: false, reason: `${name} is a protected branch, so its remote history is never rewritten.` };
  }
  if (!upstream || branch.is_gone) {
    return { ok: false, reason: `${name} has no branch on a remote to replace. A plain push publishes it.` };
  }
  // A remote's own name may contain a slash, so the branch is what is cut off.
  const suffix = `/${name}`;
  if (!upstream.endsWith(suffix) || upstream.length === suffix.length) {
    return { ok: false, reason: `${name} tracks ${upstream}, a branch of another name.` };
  }
  if (branch.behind_count === 0) {
    return { ok: false, reason: `Nothing on ${upstream} would be replaced. A plain push is enough.` };
  }
  return { ok: true, remote: upstream.slice(0, -suffix.length), branch: name };
}

/**
 * Asks, then pushes with a lease. `null` when the person said no. `target` is
 * the repository the branch was read from, taken before the question so that a
 * tab switch under the dialog cannot send the push somewhere else.
 */
export async function confirmForcePush(
  branch: ForcePushBranch | null | undefined,
  target: MutationTarget | null = repoStore.captureTarget(),
): Promise<MutationOutcome | null> {
  const plan = planForcePush(branch);
  if (!plan.ok) return { ok: false, error: plan.reason, surfaced: false };
  const behind = branch!.behind_count;
  const confirmed = await askConfirm({
    title: `Force push ${plan.branch}?`,
    message:
      `This replaces ${plan.remote}/${plan.branch} with your local ${plan.branch}. ` +
      `${behind} commit${behind === 1 ? "" : "s"} there that your branch does not have will be dropped from it.\n\n` +
      "Git refuses the push if the remote branch has work you have not fetched and seen (--force-with-lease --force-if-includes).",
    confirmLabel: "Force push",
    destructive: true,
  });
  if (!confirmed) return null;
  return repoStore.push(plan.remote, plan.branch, true, target);
}
