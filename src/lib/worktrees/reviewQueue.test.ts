// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { BranchInfo, WorktreeInfo } from "../branches/types";
import {
  buildBatchMergeLanes,
  dirtyReviewQueue,
  eligibleLandWorktrees,
  isCleanAheadWorktree,
  laneReviewBase,
  stepReviewQueue,
  worktreeReviewQueue,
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

  it("queues clean lanes with commits of their own beside the dirty ones", () => {
    const ahead = { ahead: 2, behind: 1 };
    const mixed = [
      wt({ path: "/repo", name: "main", branch: "main", is_main: true, main_divergence: ahead }),
      wt({ path: "/w/dirty", name: "dirty", dirty_files: 3, main_divergence: ahead }),
      wt({ path: "/w/ahead", name: "ahead", main_divergence: ahead }),
      wt({ path: "/w/behind", name: "behind", main_divergence: { ahead: 0, behind: 2 } }),
      wt({ path: "/w/detached", name: "detached", branch: null, is_detached: true, main_divergence: ahead }),
      wt({ path: "/w/unread", name: "unread", dirty_files: null, main_divergence: ahead }),
      wt({ path: "/w/unmeasured", name: "unmeasured", main_divergence: null }),
    ];
    expect(mixed.filter(isCleanAheadWorktree).map((w) => w.name)).toEqual(["ahead"]);
    const queue = worktreeReviewQueue(mixed);
    expect(queue.map((w) => w.name)).toEqual(["dirty", "ahead"]);
    expect(stepReviewQueue(queue, "/w/dirty", 1)?.name).toBe("ahead");
  });

  it("reads a lane from the branch its commits were counted against, never from another one", () => {
    const branch = (over: Partial<BranchInfo>) => ({ is_remote: false, ...over }) as BranchInfo;
    const lane = branch({ name: "feat/a", compared_to: "main" });
    const main = branch({ name: "main" });
    const tracked = branch({ name: "origin/main", is_remote: true, remote_name: "origin" });
    expect(laneReviewBase([lane, tracked, main], "feat/a", "main")).toBe("main");
    // Without a local default branch the store falls back to the branch checked out.
    expect(laneReviewBase([lane, branch({ name: "feat/b" }), tracked], "feat/a", "feat/b")).toBe("origin/main");
    expect(laneReviewBase([lane, branch({ name: "feat/b" })], "feat/a", "feat/b")).toBeNull();
    // An older git measures nothing, so the default branch names the base.
    expect(laneReviewBase([branch({ name: "feat/a" }), main], "feat/a", "main")).toBe("main");
    expect(laneReviewBase([], "feat/a", null)).toBeNull();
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
