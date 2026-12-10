import { describe, expect, it, vi } from "vitest";
import { isCommitOid, resolveBranchCompareTargets } from "./branchCompare";
import type { BranchInfo } from "./types";

const BASE = "a".repeat(40);
const TARGET = "b".repeat(40);
const HEAD = "c".repeat(40);

function branch(partial: Partial<BranchInfo> & Pick<BranchInfo, "name">): BranchInfo {
  return {
    is_current: false,
    is_remote: false,
    tip_commit_id: TARGET,
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 1,
    last_author: "Ada",
    last_summary: "feat: work",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...partial,
  };
}

describe("isCommitOid", () => {
  it("accepts hex commit OIDs and rejects branch names or empty values", () => {
    expect(isCommitOid(BASE)).toBe(true);
    expect(isCommitOid("deadbee")).toBe(true);
    expect(isCommitOid("main")).toBe(false);
    expect(isCommitOid("origin/main")).toBe(false);
    expect(isCommitOid("")).toBe(false);
    expect(isCommitOid(null)).toBe(false);
    expect(isCommitOid("a".repeat(65))).toBe(false);
  });
});

describe("resolveBranchCompareTargets", () => {
  it("resolves base and target tip OIDs directly from branch metadata without calling cmd_get_head_id", async () => {
    const getHeadId = vi.fn(async () => HEAD);
    const main = branch({ name: "main", is_current: true, is_default: true, tip_commit_id: BASE });
    const feat = branch({ name: "feat/compare", tip_commit_id: TARGET });

    const result = await resolveBranchCompareTargets({
      target: feat,
      branches: [main, feat],
      currentBranch: "main",
      defaultBranch: "main",
      repoPath: "/repo",
      getHeadId,
    });

    expect(result).toEqual({ ok: true, from: BASE, to: TARGET });
    expect(getHeadId).not.toHaveBeenCalled();
  });

  it("resolves remote target branches using the remote branch's own tip OID", async () => {
    const getHeadId = vi.fn(async () => HEAD);
    const main = branch({ name: "main", is_current: true, tip_commit_id: BASE });
    const localFeat = branch({ name: "feat", is_remote: false, tip_commit_id: "1".repeat(40) });
    const remoteFeat = branch({ name: "origin/feat", is_remote: true, remote_name: "origin", tip_commit_id: TARGET });

    const result = await resolveBranchCompareTargets({
      target: remoteFeat,
      branches: [main, localFeat, remoteFeat],
      currentBranch: "main",
      defaultBranch: "main",
      repoPath: "/repo",
      getHeadId,
    });

    expect(result).toEqual({ ok: true, from: BASE, to: TARGET });
  });

  it("falls back to cmd_get_head_id when HEAD is detached or current branch has no tip OID", async () => {
    const getHeadId = vi.fn(async () => HEAD);
    const feat = branch({ name: "feat/compare", tip_commit_id: TARGET });

    const result = await resolveBranchCompareTargets({
      target: feat,
      branches: [feat],
      currentBranch: null,
      defaultBranch: "main",
      repoPath: "/repo",
      getHeadId,
    });

    expect(getHeadId).toHaveBeenCalledWith("/repo");
    expect(result).toEqual({ ok: true, from: HEAD, to: TARGET });
  });

  it("falls back to defaultBranch tip OID when cmd_get_head_id fails", async () => {
    const getHeadId = vi.fn(async () => {
      throw new Error("unborn HEAD");
    });
    const main = branch({ name: "main", is_default: true, tip_commit_id: BASE });
    const feat = branch({ name: "feat/compare", tip_commit_id: TARGET });

    const result = await resolveBranchCompareTargets({
      target: feat,
      branches: [main, feat],
      currentBranch: null,
      defaultBranch: "main",
      repoPath: "/repo",
      getHeadId,
    });

    expect(result).toEqual({ ok: true, from: BASE, to: TARGET });
  });

  it("fails gracefully when the target branch tip OID cannot be resolved", async () => {
    const getHeadId = vi.fn(async () => HEAD);
    const main = branch({ name: "main", is_current: true, tip_commit_id: BASE });
    const broken = branch({ name: "broken", tip_commit_id: "" });

    const result = await resolveBranchCompareTargets({
      target: broken,
      branches: [main, broken],
      currentBranch: "main",
      defaultBranch: "main",
      repoPath: "/repo",
      getHeadId,
    });

    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.reason).toContain("broken");
    }
  });

  it("fails gracefully when the base commit OID cannot be resolved", async () => {
    const getHeadId = vi.fn(async () => {
      throw new Error("no HEAD");
    });
    const feat = branch({ name: "feat/compare", tip_commit_id: TARGET });

    const result = await resolveBranchCompareTargets({
      target: feat,
      branches: [feat],
      currentBranch: null,
      defaultBranch: null,
      repoPath: "/repo",
      getHeadId,
    });

    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.reason).toContain("current branch commit couldn't be resolved");
    }
  });
});
