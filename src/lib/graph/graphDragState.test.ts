// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import {
  canDropOnTarget,
  describePickedPayload,
  dropTargetKey,
  graphBranchToMergeRef,
  graphDragState,
  isDraggableBranchRef,
  parseGraphDragPayload,
  serializeGraphDragPayload,
  type GraphBranchPayload,
  type GraphCommitPayload,
  type GraphDropTarget,
} from "./graphDragState.svelte";

const mainTarget: GraphDropTarget = {
  name: "main",
  branchKind: "current-branch",
  commitId: "aaaa1111",
};

const featureTarget: GraphDropTarget = {
  name: "feature",
  branchKind: "local-branch",
  commitId: "bbbb2222",
};

const remoteMainTarget: GraphDropTarget = {
  name: "origin/main",
  branchKind: "remote-branch",
  commitId: "cccc3333",
};

const featureBranch: GraphBranchPayload = {
  kind: "branch",
  name: "feature",
  branchKind: "local-branch",
  commitId: "bbbb2222",
};

const remoteFeatureBranch: GraphBranchPayload = {
  kind: "branch",
  name: "origin/feature",
  branchKind: "remote-branch",
  commitId: "dddd4444",
};

const commitPayload: GraphCommitPayload = {
  kind: "commit",
  commitId: "eeee555566667777",
  summary: "feat: add graph drop",
};

describe("isDraggableBranchRef", () => {
  it("accepts current, local, and remote branches and rejects head, tag, and other refs", () => {
    expect(isDraggableBranchRef({ name: "main", kind: "current-branch" })).toBe(true);
    expect(isDraggableBranchRef({ name: "feature", kind: "local-branch" })).toBe(true);
    expect(isDraggableBranchRef({ name: "origin/main", kind: "remote-branch" })).toBe(true);
    expect(isDraggableBranchRef({ name: "HEAD", kind: "head" })).toBe(false);
    expect(isDraggableBranchRef({ name: "v1.0.0", kind: "tag" })).toBe(false);
    expect(isDraggableBranchRef({ name: "notes/commits", kind: "other" })).toBe(false);
  });
});

describe("graphBranchToMergeRef", () => {
  it("formats local and remote branches into fully qualified refs", () => {
    expect(graphBranchToMergeRef({ name: "feature", branchKind: "local-branch" })).toBe("refs/heads/feature");
    expect(graphBranchToMergeRef({ name: "main", branchKind: "current-branch" })).toBe("refs/heads/main");
    expect(graphBranchToMergeRef({ name: "origin/feature", branchKind: "remote-branch" })).toBe("refs/remotes/origin/feature");
  });
});

describe("canDropOnTarget", () => {
  it("allows branch onto a different branch and rejects self-drops", () => {
    expect(canDropOnTarget(featureBranch, mainTarget)).toBe(true);
    expect(canDropOnTarget(featureBranch, remoteMainTarget)).toBe(true);
    expect(canDropOnTarget(remoteFeatureBranch, mainTarget)).toBe(true);
    expect(canDropOnTarget(featureBranch, featureTarget)).toBe(false);
    expect(
      canDropOnTarget(
        { kind: "branch", name: "main", branchKind: "current-branch", commitId: "aaaa1111" },
        { name: "main", branchKind: "local-branch", commitId: "aaaa1111" },
      ),
    ).toBe(false);
    expect(
      canDropOnTarget(
        { kind: "branch", name: "origin/main", branchKind: "remote-branch", commitId: "cccc3333" },
        remoteMainTarget,
      ),
    ).toBe(false);
  });

  it("allows commit onto local/current branch and rejects remote branch or empty targets", () => {
    expect(canDropOnTarget(commitPayload, mainTarget)).toBe(true);
    expect(canDropOnTarget(commitPayload, featureTarget)).toBe(true);
    expect(canDropOnTarget(commitPayload, remoteMainTarget)).toBe(false);
    expect(canDropOnTarget(null, mainTarget)).toBe(false);
    expect(canDropOnTarget(commitPayload, null)).toBe(false);
    expect(canDropOnTarget(commitPayload, { name: "   ", branchKind: "local-branch", commitId: "1" })).toBe(false);
  });
});

describe("payload serialization", () => {
  it("round-trips branch and commit payloads and rejects malformed input", () => {
    expect(parseGraphDragPayload(serializeGraphDragPayload(featureBranch))).toEqual(featureBranch);
    expect(parseGraphDragPayload(serializeGraphDragPayload(commitPayload))).toEqual(commitPayload);
    expect(parseGraphDragPayload(null)).toBeNull();
    expect(parseGraphDragPayload("")).toBeNull();
    expect(parseGraphDragPayload("{not json")).toBeNull();
    expect(parseGraphDragPayload("42")).toBeNull();
    expect(parseGraphDragPayload(JSON.stringify({ kind: "branch", name: "", branchKind: "local-branch", commitId: "a" }))).toBeNull();
    expect(parseGraphDragPayload(JSON.stringify({ kind: "branch", name: "v1", branchKind: "tag", commitId: "a" }))).toBeNull();
    expect(parseGraphDragPayload(JSON.stringify({ kind: "commit", commitId: "" }))).toBeNull();
    expect(parseGraphDragPayload(JSON.stringify({ kind: "unknown" }))).toBeNull();
  });

  it("describes picked payloads concisely", () => {
    expect(describePickedPayload(featureBranch)).toBe("branch feature");
    expect(describePickedPayload(commitPayload)).toBe("commit eeee555");
  });
});

describe("graphDragState store", () => {
  beforeEach(() => {
    graphDragState.resetForTests();
  });

  it("tracks pointer drag lifecycle, hover target, drop resolution, and dragend cleanup", () => {
    expect(graphDragState.isActive).toBe(false);
    expect(graphDragState.isKeyboardPicking).toBe(false);

    graphDragState.startPointerDrag(featureBranch);
    expect(graphDragState.isActive).toBe(true);
    expect(graphDragState.mode).toBe("pointer");
    expect(graphDragState.payload).toEqual(featureBranch);
    expect(graphDragState.canDropOn(mainTarget)).toBe(true);
    expect(graphDragState.canDropOn(featureTarget)).toBe(false);

    const key = dropTargetKey(mainTarget.commitId, { name: mainTarget.name, kind: mainTarget.branchKind });
    graphDragState.setHoveredTarget(key);
    expect(graphDragState.hoveredTargetKey).toBe(key);

    expect(graphDragState.resolveDrop(mainTarget)).toEqual({
      kind: "branch-onto-branch",
      source: featureBranch,
      target: mainTarget,
    });
    expect(graphDragState.resolveDrop(featureTarget)).toBeNull();

    graphDragState.cancel("dragend");
    expect(graphDragState.isActive).toBe(false);
    expect(graphDragState.hoveredTargetKey).toBeNull();
    expect(graphDragState.mode).toBeNull();
  });

  it("resolves drop from fallback payload when reactive state was cleared", () => {
    expect(graphDragState.resolveDrop(mainTarget, commitPayload)).toEqual({
      kind: "commit-onto-branch",
      commit: commitPayload,
      target: mainTarget,
    });
    expect(graphDragState.resolveDrop(remoteMainTarget, commitPayload)).toBeNull();
  });

  it("tracks keyboard pick announcements and cancels cleanly on Escape, blur, and repo-switch", () => {
    graphDragState.startKeyboardPick(commitPayload);
    expect(graphDragState.isKeyboardPicking).toBe(true);
    expect(graphDragState.announcement).toContain("Picked commit eeee555");

    graphDragState.cancel("escape");
    expect(graphDragState.isActive).toBe(false);
    expect(graphDragState.announcement).toContain("Cancelled pick of commit eeee555");

    graphDragState.startKeyboardPick(featureBranch);
    graphDragState.cancel("blur");
    expect(graphDragState.isActive).toBe(false);
    expect(graphDragState.announcement).toContain("Cancelled pick of branch feature");

    graphDragState.startPointerDrag(featureBranch);
    graphDragState.cancel("escape");
    expect(graphDragState.announcement).toContain("Cancelled drag of branch feature");

    graphDragState.announce("Custom notice");
    expect(graphDragState.announcement).toBe("Custom notice");
  });
});
