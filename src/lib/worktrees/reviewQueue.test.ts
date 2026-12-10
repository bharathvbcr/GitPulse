import { describe, expect, it } from "vitest";
import type { WorktreeInfo } from "../branches/types";
import type { WorktreeMergeBatchOutcome, WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
import {
  buildBatchMergeLanes,
  defaultWorktreeParentDir,
  describeHeldReason,
  dirtyReviewQueue,
  eligibleLandWorktrees,
  outcomeHasTeardownNotice,
  sanitizeWorktreeBranchSlug,
  stepReviewQueue,
  suggestWorktreePath,
  summarizeBatchResult,
  worktreeScanSummary,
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

  it("summarizes scan coverage across empty, fully scanned, bare, and partial >64 lists", () => {
    expect(worktreeScanSummary([])).toEqual({ scanned: 0, unscanned: 0, total: 0 });
    expect(worktreeScanSummary(list)).toEqual({ scanned: 5, unscanned: 0, total: 5 });

    // Bare worktrees have no working tree and must not count toward total or unscanned.
    const withBare: WorktreeInfo[] = [
      ...list,
      wt({ path: "/repo/.git", name: "bare", branch: null, is_bare: true, dirty_files: null }),
    ];
    expect(worktreeScanSummary(withBare)).toEqual({ scanned: 5, unscanned: 0, total: 5 });

    // Partial scan past MAX_DIRTY_SCANS (64): 64 scanned + 6 unscanned + 1 bare.
    const large: WorktreeInfo[] = [
      wt({ path: "/repo/.git", name: "bare", branch: null, is_bare: true, dirty_files: null }),
      ...Array.from({ length: 64 }, (_, i) =>
        wt({
          path: `/repo/.gitpulse/worktrees/s-${i}`,
          name: `s-${i}`,
          branch: `feat/s-${i}`,
          dirty_files: i % 5 === 0 ? 2 : 0,
        }),
      ),
      ...Array.from({ length: 6 }, (_, i) =>
        wt({
          path: `/repo/.gitpulse/worktrees/u-${i}`,
          name: `u-${i}`,
          branch: `feat/u-${i}`,
          dirty_files: null,
          scan_note: "Skipped dirty scan after 64 worktrees",
        }),
      ),
    ];
    expect(worktreeScanSummary(large)).toEqual({ scanned: 64, unscanned: 6, total: 70 });

    // Unscanned worktrees remain excluded from dirty review queue and clean land queue.
    const unscannedPaths = new Set(large.filter((w) => !w.is_bare && w.dirty_files === null).map((w) => w.path));
    expect(dirtyReviewQueue(large).some((w) => unscannedPaths.has(w.path))).toBe(false);
    expect(eligibleLandWorktrees(large).some((w) => unscannedPaths.has(w.path))).toBe(false);
  });

  it("generates sibling worktree paths and never suggests paths inside .gitpulse/worktrees/", () => {
    expect(defaultWorktreeParentDir("/Users/dev/GitPulse")).toBe("/Users/dev");
    expect(defaultWorktreeParentDir("/Users/dev/GitPulse/")).toBe("/Users/dev");
    expect(defaultWorktreeParentDir("/Users/dev/GitPulse/.gitpulse/worktrees/lane-1")).toBe("/Users/dev");
    expect(defaultWorktreeParentDir("C:\\work\\GitPulse\\.gitpulse\\worktrees\\lane-1")).toBe("C:\\work");
    expect(defaultWorktreeParentDir(null)).toBe("");

    expect(sanitizeWorktreeBranchSlug("feat/auth/login page")).toBe("feat-auth-login-page");
    expect(sanitizeWorktreeBranchSlug("  ..fix--bug.. ")).toBe("fix-bug");

    expect(suggestWorktreePath("/Users/dev/GitPulse", "feat/land-modal")).toBe(
      "/Users/dev/GitPulse-feat-land-modal",
    );
    expect(suggestWorktreePath("/Users/dev/GitPulse", "")).toBe(
      "/Users/dev/GitPulse-worktree",
    );
    expect(suggestWorktreePath("/Users/dev/GitPulse", "feat/land-modal", "/tmp/worktrees")).toBe(
      "/tmp/worktrees/GitPulse-feat-land-modal",
    );
    const fromInternalLane = suggestWorktreePath(
      "/Users/dev/GitPulse/.gitpulse/worktrees/attempt-42",
      "fix/conflicts",
    );
    expect(fromInternalLane).toBe("/Users/dev/GitPulse-fix-conflicts");
    expect(fromInternalLane).not.toContain(".gitpulse/worktrees");
  });

  it("describes held reasons in plain language and summarizes batch outcomes accurately", () => {
    expect(describeHeldReason("checkout_dirty")).toContain("uncommitted changes");
    expect(describeHeldReason("checkout_unreadable")).toContain("couldn't be inspected");
    expect(describeHeldReason("checkout_locked")).toContain("locked");
    expect(describeHeldReason("commit_hooks")).toContain("commit hooks");

    const baseOutcome = (over: Partial<WorktreeMergeBatchOutcome>): WorktreeMergeBatchOutcome => ({
      branch: "feat/a",
      worktree_path: "/repo-a",
      ok: true,
      already_landed: false,
      source_oid: "1111111",
      landed_oid: "2222222",
      before_oid: "0000000",
      batch_tip: "2222222",
      checkout_advanced: true,
      checkout_note: null,
      green_ref_note: null,
      would_refuse: null,
      worktree_removed: true,
      removal_error: null,
      branch_deleted: true,
      branch_error: null,
      error_code: null,
      error: null,
      conflict_paths: [],
      held_reason: null,
      ...over,
    });

    const cleanResult: WorktreeMergeBatchResult = {
      target_branch: "main",
      before_oid: "0000000",
      after_oid: "2222222",
      policy: { status: "allow", reason: null } as unknown as WorktreeMergeBatchResult["policy"],
      outcomes: [baseOutcome({ branch: "feat/clean" })],
    };
    expect(outcomeHasTeardownNotice(cleanResult.outcomes[0])).toBe(false);
    expect(summarizeBatchResult(cleanResult)).toEqual({
      total: 1,
      landed: 1,
      failed: 0,
      noticeCount: 0,
      hasIssues: false,
    });

    const noticeResult: WorktreeMergeBatchResult = {
      ...cleanResult,
      outcomes: [
        baseOutcome({
          branch: "feat/teardown-warn",
          worktree_removed: false,
          removal_error: "directory busy",
        }),
      ],
    };
    expect(outcomeHasTeardownNotice(noticeResult.outcomes[0])).toBe(true);
    expect(summarizeBatchResult(noticeResult)).toEqual({
      total: 1,
      landed: 1,
      failed: 0,
      noticeCount: 1,
      hasIssues: true,
    });

    const mixedResult: WorktreeMergeBatchResult = {
      ...cleanResult,
      outcomes: [
        baseOutcome({ branch: "feat/ok" }),
        baseOutcome({
          branch: "feat/conflict",
          ok: false,
          error_code: "conflict",
          error: "Merge conflict in 2 files",
          conflict_paths: ["src/a.ts", "src/b.ts"],
          worktree_removed: false,
          branch_deleted: false,
        }),
      ],
    };
    expect(summarizeBatchResult(mixedResult)).toEqual({
      total: 2,
      landed: 1,
      failed: 1,
      noticeCount: 0,
      hasIssues: true,
    });
  });
});
