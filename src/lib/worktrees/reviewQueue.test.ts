import { describe, expect, it } from "vitest";
import type { WorktreeInfo } from "../branches/types";
import {
  buildBatchMergeLanes,
  dirtyReviewQueue,
  eligibleLandWorktrees,
  stepReviewQueue,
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
        unverified_override_reason: null,
      },
      {
        worktree_path: "/repo/.gitpulse/worktrees/e",
        branch: "gitpulse/task-e",
        source_oid: "deadbeef",
        squash: true,
        commit_message: null,
        hot_files: null,
        verify_in_scratch: true,
        unverified_override_reason: null,
      },
    ]);
  });

  it("defaults verify_in_scratch to true when options.verifyInScratch is omitted and forwards override reasons only when unverified", () => {
    const defaultLanes = buildBatchMergeLanes(
      list,
      new Set(["/repo/.gitpulse/worktrees/b"]),
    );
    expect(defaultLanes).toHaveLength(1);
    expect(defaultLanes[0].verify_in_scratch).toBe(true);
    expect(defaultLanes[0].unverified_override_reason).toBeNull();

    const overrideLanes = buildBatchMergeLanes(
      list,
      new Set(["/repo/.gitpulse/worktrees/b"]),
      { verifyInScratch: false, unverifiedOverrideReason: "  urgent hotfix without CI  " },
    );
    expect(overrideLanes).toHaveLength(1);
    expect(overrideLanes[0].verify_in_scratch).toBe(false);
    expect(overrideLanes[0].unverified_override_reason).toBe("urgent hotfix without CI");
  });
});
