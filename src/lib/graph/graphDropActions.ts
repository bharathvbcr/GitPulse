// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Confirmation-gated routing for commit-graph drops.
 *
 * Every branch merge, branch rebase, and commit cherry-pick triggered from a
 * graph drag or keyboard drop passes through this module. No Git mutation runs
 * without an explicit user confirmation dialog:
 * - Merge opens `MergeBranchDialog` (after optional checkout confirmation when
 *   the target branch is not checked out).
 * - Rebase opens `RebaseModal` pre-filled with `initialOnto` (after optional
 *   checkout confirmation when the source branch is not checked out).
 * - Cherry-pick prompts with `askConfirm` (including checkout confirmation when
 *   the target branch is not checked out) before invoking `replayCommit`.
 */
import { get } from "svelte/store";
import type { MergeRequest } from "../branches/mergeSelection";
import { replayCommit } from "../branches/commitActions";
import { askConfirm } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import {
  graphBranchToMergeRef,
  type GraphBranchPayload,
  type GraphCommitPayload,
  type GraphDropTarget,
} from "./graphDragState.svelte";

export interface GraphDropActionDeps {
  getRepoState?: () => { currentPath: string | null; currentBranch: string | null };
  askConfirm?: typeof askConfirm;
  checkoutBranch?: (branchName: string) => Promise<{ ok: boolean; error?: string | null }>;
  replayCommit?: typeof replayCommit;
  openMergeDialog: (request: MergeRequest) => void;
  openRebaseDialog: (initialOnto: string) => void;
  notifyError?: (message: string) => void;
  reportFailure?: typeof reportFailure;
}

const defaultRepoState = () => {
  const s = get(repoStore);
  return { currentPath: s.currentPath, currentBranch: s.currentBranch };
};

/**
 * Routes a branch-onto-branch Merge choice to `MergeBranchDialog`.
 * Prompts to check out the target branch first when it is not HEAD.
 */
export async function routeBranchMergeDrop(
  source: GraphBranchPayload,
  target: GraphDropTarget,
  deps: GraphDropActionDeps,
): Promise<boolean> {
  const getRepo = deps.getRepoState ?? defaultRepoState;
  const confirm = deps.askConfirm ?? askConfirm;
  const checkout = deps.checkoutBranch ?? ((name: string) => repoStore.checkoutBranch(name));
  const notifyError = deps.notifyError ?? ((msg: string) => toastStore.error(msg));
  const fail = deps.reportFailure ?? reportFailure;

  const state = getRepo();
  if (!state.currentPath) return false;

  if (target.branchKind === "remote-branch") {
    notifyError(`Can't merge directly into remote branch ${target.name}. Check out a local branch or rebase onto ${target.name}.`);
    return false;
  }

  if (state.currentBranch !== target.name) {
    const confirmed = await confirm({
      title: `Check out ${target.name} first?`,
      message: `Merging updates the checked-out branch. Check out ${target.name} now to merge ${source.name} into it?`,
      confirmLabel: `Check out ${target.name}`,
    });
    if (!confirmed) return false;
    const outcome = await checkout(target.name);
    if (!fail(outcome as Parameters<typeof reportFailure>[0], `Couldn't check out ${target.name}`)) {
      return false;
    }
  }

  const nextState = getRepo();
  if (!nextState.currentPath) return false;
  deps.openMergeDialog({
    repoPath: nextState.currentPath,
    targetBranch: target.name,
    sourceRef: graphBranchToMergeRef(source),
    mode: "default",
  });
  return true;
}

/**
 * Routes a branch-onto-branch Rebase choice to `RebaseModal` pre-filled with
 * `target.name` as `initialOnto`. Prompts to check out `source` first when it
 * is a local branch that is not currently checked out.
 */
export async function routeBranchRebaseDrop(
  source: GraphBranchPayload,
  target: GraphDropTarget,
  deps: GraphDropActionDeps,
): Promise<boolean> {
  const getRepo = deps.getRepoState ?? defaultRepoState;
  const confirm = deps.askConfirm ?? askConfirm;
  const checkout = deps.checkoutBranch ?? ((name: string) => repoStore.checkoutBranch(name));
  const notifyError = deps.notifyError ?? ((msg: string) => toastStore.error(msg));
  const fail = deps.reportFailure ?? reportFailure;

  const state = getRepo();
  if (!state.currentPath) return false;

  if (source.branchKind === "remote-branch") {
    notifyError(`Can't rebase remote branch ${source.name} directly. Check out a local branch first or merge ${source.name} into ${target.name}.`);
    return false;
  }

  if (state.currentBranch !== source.name) {
    const confirmed = await confirm({
      title: `Check out ${source.name} first?`,
      message: `Rebasing replays commits from the checked-out branch onto ${target.name}. Check out ${source.name} now to open the rebase planner?`,
      confirmLabel: `Check out ${source.name}`,
    });
    if (!confirmed) return false;
    const outcome = await checkout(source.name);
    if (!fail(outcome as Parameters<typeof reportFailure>[0], `Couldn't check out ${source.name}`)) {
      return false;
    }
  }

  deps.openRebaseDialog(target.name);
  return true;
}

/**
 * Routes a commit-onto-branch drop through an explicit `askConfirm` dialog
 * before invoking `replayCommit("cherry-pick", commit.commitId)`.
 */
export async function routeCommitCherryPickDrop(
  commit: GraphCommitPayload,
  target: GraphDropTarget,
  deps: Pick<
    GraphDropActionDeps,
    "getRepoState" | "askConfirm" | "checkoutBranch" | "replayCommit" | "notifyError" | "reportFailure"
  > = {},
): Promise<boolean> {
  const getRepo = deps.getRepoState ?? defaultRepoState;
  const confirm = deps.askConfirm ?? askConfirm;
  const checkout = deps.checkoutBranch ?? ((name: string) => repoStore.checkoutBranch(name));
  const replay = deps.replayCommit ?? replayCommit;
  const notifyError = deps.notifyError ?? ((msg: string) => toastStore.error(msg));
  const fail = deps.reportFailure ?? reportFailure;

  const state = getRepo();
  if (!state.currentPath) return false;

  if (target.branchKind === "remote-branch") {
    notifyError(`Can't cherry-pick directly onto remote branch ${target.name}. Check out a local branch first.`);
    return false;
  }

  const shortSha = commit.commitId.slice(0, 7);
  const summaryNote = commit.summary.trim() ? ` ("${commit.summary.trim()}")` : "";
  const needsCheckout = state.currentBranch !== target.name;

  const confirmed = await confirm(
    needsCheckout
      ? {
          title: `Check out ${target.name} and cherry-pick?`,
          message: `Cherry-pick applies commits onto the checked-out branch. Check out ${target.name} and apply commit ${shortSha}${summaryNote}?`,
          confirmLabel: "Check out & Cherry-pick",
        }
      : {
          title: `Cherry-pick onto ${target.name}?`,
          message: `Apply commit ${shortSha}${summaryNote} onto ${target.name}?`,
          confirmLabel: "Cherry-pick",
        },
  );
  if (!confirmed) return false;

  if (needsCheckout) {
    const outcome = await checkout(target.name);
    if (!fail(outcome as Parameters<typeof reportFailure>[0], `Couldn't check out ${target.name}`)) {
      return false;
    }
  }

  return replay("cherry-pick", commit.commitId);
}
