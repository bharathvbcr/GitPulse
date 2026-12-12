import { describe, expect, it } from "vitest";
import type { BranchInfo } from "./types";
import { formatPushTarget, resolveBranchRemote, resolveRemoteFromUpstream } from "./pushTarget";

function branch(partial: Partial<BranchInfo> & { name: string }): BranchInfo {
  return {
    is_current: false,
    is_remote: false,
    tip_commit_id: "abc1234",
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 0,
    last_author: "",
    last_summary: "",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...partial,
  };
}

describe("pushTarget helpers", () => {
  it("resolves a branch's configured remote from its upstream ref", () => {
    const branches = [
      branch({ name: "main", is_current: true, upstream: "origin/main" }),
      branch({ name: "feat/a", upstream: "fork/feat/a" }),
      branch({ name: "origin/main", is_remote: true, remote_name: "origin" }),
      branch({ name: "fork/feat/a", is_remote: true, remote_name: "fork" }),
    ];
    expect(resolveBranchRemote("main", branches)).toBe("origin");
    expect(resolveBranchRemote("feat/a", branches)).toBe("fork");
    expect(resolveBranchRemote("unpublished", branches)).toBeUndefined();
  });

  it("prefers the longest matching remote name when a remote contains a slash", () => {
    const branches = [
      branch({ name: "feat/x", upstream: "team/fork/feat/x" }),
      branch({ name: "team/other", is_remote: true, remote_name: "team" }),
      branch({ name: "team/fork/feat/x", is_remote: true, remote_name: "team/fork" }),
    ];
    expect(resolveBranchRemote("feat/x", branches)).toBe("team/fork");
    expect(resolveRemoteFromUpstream("team/fork/feat/x", branches)).toBe("team/fork");
  });

  it("falls back to the first path segment when remote rows are absent", () => {
    expect(resolveRemoteFromUpstream("upstream/release/v2")).toBe("upstream");
    expect(resolveRemoteFromUpstream("  ")).toBeUndefined();
    expect(resolveRemoteFromUpstream(null)).toBeUndefined();
  });

  it("formats push targets without fabricating origin", () => {
    expect(formatPushTarget("fork", "feat/a")).toBe("fork/feat/a");
    expect(formatPushTarget(undefined, "feat/a")).toBe("feat/a");
    expect(formatPushTarget("fork", undefined)).toBe("fork");
    expect(formatPushTarget(undefined, undefined)).toBe("upstream");
  });
});
