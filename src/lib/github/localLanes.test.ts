import { describe, expect, it } from "vitest";
import { branchProposalHashHex, summarizePrLocalLanes } from "./localLanes";
import type { WorktreeInfo } from "../branches/types";
import type { CollisionRisk } from "../insights/types";
import type { NonStandardRefInventory } from "../ops/model";

describe("localLanes", () => {
  it("computes the 16-hex SHA-256 prefix matching Rust branch_proposal_hash", async () => {
    const hash = await branchProposalHashHex("main");
    expect(hash).toBe("0d6e4079e36703eb");
    expect(await branchProposalHashHex("refs/heads/main")).toBe(hash);
  });

  it("matches colliding worktrees and pending proposals targeting the PR base branch", async () => {
    const mainHash = await branchProposalHashHex("main");
    const otherHash = await branchProposalHashHex("release");
    const worktrees: WorktreeInfo[] = [
      {
        path: "/repo",
        branch: "main",
        head_oid: "a".repeat(40),
        is_main: true,
        is_detached: false,
        is_locked: false,
        lock_reason: null,
        prunable: false,
        dirty_files: 0,
        staged_files: 0,
        untracked_files: 0,
        ahead: 0,
        behind: 0,
        name: "repo",
      } as WorktreeInfo,
      {
        path: "/repo.wt-fix-auth",
        branch: "mavi/fix-auth",
        head_oid: "b".repeat(40),
        is_main: false,
        is_detached: false,
        is_locked: false,
        lock_reason: null,
        prunable: false,
        dirty_files: 2,
        staged_files: 0,
        untracked_files: 0,
        ahead: 1,
        behind: 0,
        name: "repo.wt-fix-auth",
      } as WorktreeInfo,
    ];
    const risk = {
      ok: true,
      error: "",
      overlapping_files: 1,
      worktrees_involved: 2,
      scanned_worktrees: 2,
      unscanned_worktrees: 0,
      failed_worktrees: 0,
      truncated: false,
      items: [
        {
          path: "src/auth/session.rs",
          worktrees: ["/repo.wt-fix-auth"],
        },
      ],
      shared_worktree_files: 0,
      shared_worktrees: [],
      sessions_ok: true,
      sessions_error: "",
    } as unknown as CollisionRisk;
    const inventory = {
      namespaces: [
        {
          namespace: "refs/gitpulse/proposals/",
          count: 2,
          samples: [
            { refname: `refs/gitpulse/proposals/${mainHash}/${"1".repeat(40)}`, objectname: "2".repeat(40) },
            { refname: `refs/gitpulse/proposals/${otherHash}/${"3".repeat(40)}`, objectname: "4".repeat(40) },
          ],
        },
      ],
    } as unknown as NonStandardRefInventory;

    const summary = await summarizePrLocalLanes("main", worktrees, risk, inventory);
    expect(summary.baseBranch).toBe("main");
    expect(summary.collidingWorktrees).toEqual([
      {
        worktreePath: "/repo.wt-fix-auth",
        branch: "mavi/fix-auth",
        overlappingFiles: ["src/auth/session.rs"],
      },
    ]);
    expect(summary.pendingProposals).toEqual([
      `refs/gitpulse/proposals/${mainHash}/${"1".repeat(40)}`,
    ]);
  });
});
