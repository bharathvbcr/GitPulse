// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  routeBranchMergeDrop,
  routeBranchRebaseDrop,
  routeCommitCherryPickDrop,
} from "./graphDropActions";
import type {
  GraphBranchPayload,
  GraphCommitPayload,
  GraphDropTarget,
} from "./graphDragState.svelte";

const localFeature: GraphBranchPayload = {
  kind: "branch",
  name: "feature",
  branchKind: "local-branch",
  commitId: "bbbb2222",
};

const remoteFeature: GraphBranchPayload = {
  kind: "branch",
  name: "origin/feature",
  branchKind: "remote-branch",
  commitId: "cccc3333",
};

const mainHead: GraphDropTarget = {
  name: "main",
  branchKind: "current-branch",
  commitId: "aaaa1111",
};

const otherLocalTarget: GraphDropTarget = {
  name: "release",
  branchKind: "local-branch",
  commitId: "dddd4444",
};

const remoteTarget: GraphDropTarget = {
  name: "origin/main",
  branchKind: "remote-branch",
  commitId: "eeee5555",
};

const commit: GraphCommitPayload = {
  kind: "commit",
  commitId: "1234567890abcdef",
  summary: "fix: preserve scroll",
};

describe("routeBranchMergeDrop", () => {
  it("opens MergeBranchDialog directly when target is HEAD", async () => {
    const openMergeDialog = vi.fn();
    const openRebaseDialog = vi.fn();
    const askConfirm = vi.fn();
    const checkoutBranch = vi.fn();

    const ok = await routeBranchMergeDrop(localFeature, mainHead, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm,
      checkoutBranch,
      openMergeDialog,
      openRebaseDialog,
    });

    expect(ok).toBe(true);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(checkoutBranch).not.toHaveBeenCalled();
    expect(openMergeDialog).toHaveBeenCalledWith({
      repoPath: "/repo",
      targetBranch: "main",
      sourceRef: "refs/heads/feature",
      mode: "default",
    });
  });

  it("prompts checkout before merging into a non-HEAD local branch and aborts with zero mutations on cancel", async () => {
    const openMergeDialog = vi.fn();
    const checkoutBranch = vi.fn();
    const askConfirm = vi.fn().mockResolvedValue(false);

    const ok = await routeBranchMergeDrop(remoteFeature, otherLocalTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm,
      checkoutBranch,
      openMergeDialog,
      openRebaseDialog: vi.fn(),
    });

    expect(ok).toBe(false);
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(checkoutBranch).not.toHaveBeenCalled();
    expect(openMergeDialog).not.toHaveBeenCalled();
  });

  it("checks out non-HEAD target when confirmed and then opens MergeBranchDialog", async () => {
    const openMergeDialog = vi.fn();
    let currentBranch = "main";
    const checkoutBranch = vi.fn(async (name: string) => {
      currentBranch = name;
      return { ok: true };
    });

    const ok = await routeBranchMergeDrop(remoteFeature, otherLocalTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch }),
      askConfirm: vi.fn().mockResolvedValue(true),
      checkoutBranch,
      reportFailure: () => true,
      openMergeDialog,
      openRebaseDialog: vi.fn(),
    });

    expect(ok).toBe(true);
    expect(checkoutBranch).toHaveBeenCalledWith("release");
    expect(openMergeDialog).toHaveBeenCalledWith({
      repoPath: "/repo",
      targetBranch: "release",
      sourceRef: "refs/remotes/origin/feature",
      mode: "default",
    });
  });

  it("refuses merging directly into a remote branch", async () => {
    const notifyError = vi.fn();
    const openMergeDialog = vi.fn();

    const ok = await routeBranchMergeDrop(localFeature, remoteTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      notifyError,
      openMergeDialog,
      openRebaseDialog: vi.fn(),
    });

    expect(ok).toBe(false);
    expect(notifyError).toHaveBeenCalledTimes(1);
    expect(openMergeDialog).not.toHaveBeenCalled();
  });
});

describe("routeBranchRebaseDrop", () => {
  it("opens RebaseModal directly with target as initialOnto when source is HEAD", async () => {
    const openRebaseDialog = vi.fn();
    const askConfirm = vi.fn();

    const ok = await routeBranchRebaseDrop(
      { kind: "branch", name: "feature", branchKind: "current-branch", commitId: "bbbb2222" },
      mainHead,
      {
        getRepoState: () => ({ currentPath: "/repo", currentBranch: "feature" }),
        askConfirm,
        openMergeDialog: vi.fn(),
        openRebaseDialog,
      },
    );

    expect(ok).toBe(true);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(openRebaseDialog).toHaveBeenCalledWith("main");
  });

  it("prompts checkout when rebasing a non-HEAD local branch and aborts on cancel", async () => {
    const openRebaseDialog = vi.fn();
    const checkoutBranch = vi.fn();

    const ok = await routeBranchRebaseDrop(localFeature, mainHead, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm: vi.fn().mockResolvedValue(false),
      checkoutBranch,
      openMergeDialog: vi.fn(),
      openRebaseDialog,
    });

    expect(ok).toBe(false);
    expect(checkoutBranch).not.toHaveBeenCalled();
    expect(openRebaseDialog).not.toHaveBeenCalled();
  });

  it("checks out non-HEAD source branch when confirmed and opens RebaseModal with target", async () => {
    const openRebaseDialog = vi.fn();
    const checkoutBranch = vi.fn().mockResolvedValue({ ok: true });

    const ok = await routeBranchRebaseDrop(localFeature, remoteTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm: vi.fn().mockResolvedValue(true),
      checkoutBranch,
      reportFailure: () => true,
      openMergeDialog: vi.fn(),
      openRebaseDialog,
    });

    expect(ok).toBe(true);
    expect(checkoutBranch).toHaveBeenCalledWith("feature");
    expect(openRebaseDialog).toHaveBeenCalledWith("origin/main");
  });

  it("refuses rebasing a remote branch directly", async () => {
    const notifyError = vi.fn();
    const openRebaseDialog = vi.fn();

    const ok = await routeBranchRebaseDrop(remoteFeature, mainHead, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      notifyError,
      openMergeDialog: vi.fn(),
      openRebaseDialog,
    });

    expect(ok).toBe(false);
    expect(notifyError).toHaveBeenCalledTimes(1);
    expect(openRebaseDialog).not.toHaveBeenCalled();
  });
});

describe("routeCommitCherryPickDrop", () => {
  it("always prompts via askConfirm and skips replayCommit when cancelled", async () => {
    const replayCommit = vi.fn();
    const askConfirm = vi.fn().mockResolvedValue(false);

    const ok = await routeCommitCherryPickDrop(commit, mainHead, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm,
      replayCommit,
    });

    expect(ok).toBe(false);
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(replayCommit).not.toHaveBeenCalled();
  });

  it("invokes replayCommit('cherry-pick', commitId) only after explicit confirmation", async () => {
    const replayCommit = vi.fn().mockResolvedValue(true);
    const checkoutBranch = vi.fn();

    const ok = await routeCommitCherryPickDrop(commit, mainHead, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm: vi.fn().mockResolvedValue(true),
      checkoutBranch,
      replayCommit,
    });

    expect(ok).toBe(true);
    expect(checkoutBranch).not.toHaveBeenCalled();
    expect(replayCommit).toHaveBeenCalledWith("cherry-pick", commit.commitId);
  });

  it("checks out non-HEAD target branch after confirmation before invoking replayCommit", async () => {
    const replayCommit = vi.fn().mockResolvedValue(true);
    const checkoutBranch = vi.fn().mockResolvedValue({ ok: true });
    const askConfirm = vi.fn().mockResolvedValue(true);

    const ok = await routeCommitCherryPickDrop(commit, otherLocalTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm,
      checkoutBranch,
      reportFailure: () => true,
      replayCommit,
    });

    expect(ok).toBe(true);
    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Check out release and cherry-pick?",
        confirmLabel: "Check out & Cherry-pick",
      }),
    );
    expect(checkoutBranch).toHaveBeenCalledWith("release");
    expect(replayCommit).toHaveBeenCalledWith("cherry-pick", commit.commitId);
  });

  it("does not invoke replayCommit if checkout fails", async () => {
    const replayCommit = vi.fn();
    const checkoutBranch = vi.fn().mockResolvedValue({ ok: false, error: "dirty tree" });

    const ok = await routeCommitCherryPickDrop(commit, otherLocalTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      askConfirm: vi.fn().mockResolvedValue(true),
      checkoutBranch,
      reportFailure: () => false,
      replayCommit,
    });

    expect(ok).toBe(false);
    expect(replayCommit).not.toHaveBeenCalled();
  });

  it("refuses cherry-picking onto a remote branch", async () => {
    const notifyError = vi.fn();
    const replayCommit = vi.fn();

    const ok = await routeCommitCherryPickDrop(commit, remoteTarget, {
      getRepoState: () => ({ currentPath: "/repo", currentBranch: "main" }),
      notifyError,
      replayCommit,
    });

    expect(ok).toBe(false);
    expect(notifyError).toHaveBeenCalledTimes(1);
    expect(replayCommit).not.toHaveBeenCalled();
  });
});
