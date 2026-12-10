import { describe, expect, it } from "vitest";
import type { WorktreeInfo } from "../branches/types";
import {
  buildBatchMergeLanes,
  dirtyReviewQueue,
  eligibleLandWorktrees,
  stepReviewQueue,
  suggestSiblingWorktreePath,
} from "./reviewQueue";

function wt(over: Partial<WorktreeInfo>): WorktreeInfo {
  return {
    path: "/repo/.gitpulse/worktrees/w1",
    name: "w1",
    branch: "feat/w1",
    head: "abc1234",
    is_main: false,
    is_bare: false,
    is_detached: false,
    is_locked: false,
    is_prunable: false,
    dirty_files: 0,
    diff_stat: null,
    main_divergence: null,
    active_routes: [],
    ...over,
  };
}

describe("worktree reviewQueue and batch land helpers", () => {
  const list: WorktreeInfo[] = [
    wt({ path: "/repo", name: "main", branch: "main", is_main: true, dirty_files: 0 }),
    wt({ path: "/repo/.gitpulse/worktrees/a", name: "a", branch: "feat/a", dirty_files: 3 }),
    wt({ path: "/repo/.gitpulse/worktrees/b", name: "b", branch: "feat/b", dirty_files: 0 }),
    wt({ path: "/repo/.gitpulse/worktrees/c", name: "c", branch: "gitpulse/task-c", dirty_files: 1 }),
    wt({ path: "/repo/.gitpulse/worktrees/d", name: "d", branch: "feat/d", dirty_files: 0, is_locked: true }),
  ];

  it("filters dirty worktrees and steps forward/backward with wrap", () => {
    const queue = dirtyReviewQueue(list);
    expect(queue.map((w) => w.name)).toEqual(["a", "c"]);
    expect(stepReviewQueue(queue, "/repo", 1)?.name).toBe("a");
    expect(stepReviewQueue(queue, "/repo/.gitpulse/worktrees/a", 1)?.name).toBe("c");
    expect(stepReviewQueue(queue, "/repo/.gitpulse/worktrees/c", 1)?.name).toBe("a");
    expect(stepReviewQueue(queue, "/repo/.gitpulse/worktrees/a", -1)?.name).toBe("c");
  });

  it("identifies eligible clean linked worktrees and builds batch lanes", () => {
    const eligible = eligibleLandWorktrees(list);
    expect(eligible.map((w) => w.name)).toEqual(["b"]);

    const lanes = buildBatchMergeLanes(
      [...list, wt({ path: "/repo/.gitpulse/worktrees/e", name: "e", branch: "gitpulse/task-e", head: "deadbeef", dirty_files: 0 })],
      new Set(["/repo/.gitpulse/worktrees/b", "/repo/.gitpulse/worktrees/e"]),
      { verifyInScratch: true },
    );
    expect(lanes).toEqual([
      {
        worktree_path: "/repo/.gitpulse/worktrees/b",
        branch: "feat/b",
        source_oid: "abc1234",
        squash: false,
        commit_message: null,
        hot_files: null,
        verify_in_scratch: true,
      },
      {
        worktree_path: "/repo/.gitpulse/worktrees/e",
        branch: "gitpulse/task-e",
        source_oid: "deadbeef",
        squash: true,
        commit_message: null,
        hot_files: null,
        verify_in_scratch: true,
      },
    ]);
  });
});

describe("suggestSiblingWorktreePath", () => {
  it("builds a sibling folder path beside the repository from repoPath and branch", () => {
    expect(suggestSiblingWorktreePath("/Users/dev/GitPulse", "feat/land-queue")).toBe(
      "/Users/dev/GitPulse-feat-land-queue",
    );
    expect(suggestSiblingWorktreePath("/Users/dev/GitPulse/", "  fix/bug #42  ")).toBe(
      "/Users/dev/GitPulse-fix-bug-42",
    );
  });

  it("defaults the suffix when branch is empty or blank", () => {
    expect(suggestSiblingWorktreePath("/Users/dev/GitPulse", "")).toBe("/Users/dev/GitPulse-worktree");
    expect(suggestSiblingWorktreePath("/Users/dev/GitPulse", "   ")).toBe("/Users/dev/GitPulse-worktree");
    expect(suggestSiblingWorktreePath("/Users/dev/GitPulse", "///")).toBe("/Users/dev/GitPulse-worktree");
  });

  it("supports Windows paths and root-level repositories", () => {
    expect(suggestSiblingWorktreePath("C:\\dev\\GitPulse", "feat/win")).toBe(
      "C:\\dev\\GitPulse-feat-win",
    );
    expect(suggestSiblingWorktreePath("/GitPulse", "feat/root")).toBe("/GitPulse-feat-root");
  });

  it("never suggests a path inside .gitpulse/worktrees even when invoked from a task worktree or override", () => {
    const fromTaskWorktree = suggestSiblingWorktreePath(
      "/Users/dev/GitPulse/.gitpulse/worktrees/task-123",
      "feat/next",
    );
    expect(fromTaskWorktree).toBe("/Users/dev/GitPulse-feat-next");
    expect(fromTaskWorktree).not.toContain(".gitpulse/worktrees");

    const withReservedOverride = suggestSiblingWorktreePath(
      "/Users/dev/GitPulse",
      "feat/next",
      "/Users/dev/GitPulse/.gitpulse/worktrees",
    );
    expect(withReservedOverride).toBe("/Users/dev/GitPulse-feat-next");
    expect(withReservedOverride).not.toContain(".gitpulse/worktrees");
  });

  it("uses parentOverride when selecting another parent directory", () => {
    expect(
      suggestSiblingWorktreePath("/Users/dev/GitPulse", "feat/ui", "/Volumes/FastSSD/worktrees"),
    ).toBe("/Volumes/FastSSD/worktrees/GitPulse-feat-ui");
    expect(suggestSiblingWorktreePath(null, "feat/ui")).toBe("");
    expect(suggestSiblingWorktreePath("", "feat/ui")).toBe("");
  });
});

