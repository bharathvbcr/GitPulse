import { describe, expect, it } from "vitest";
import type { BranchInfo } from "./types";
import { remoteUpstreamCandidates, suggestedUpstream } from "./upstreamSelection";

function makeBranch(overrides: Partial<BranchInfo> & Pick<BranchInfo, "name">): BranchInfo {
  return {
    is_current: false,
    is_remote: false,
    tip_commit_id: "1111111111111111111111111111111111111111",
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 1700000000,
    last_author: "Alice",
    last_summary: "commit",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...overrides,
  };
}

describe("upstreamSelection", () => {
  const branches: BranchInfo[] = [
    makeBranch({ name: "main", is_current: true }),
    makeBranch({ name: "origin/HEAD", is_remote: true, remote_name: "origin" }),
    makeBranch({ name: "origin/release", is_remote: true, remote_name: "origin" }),
    makeBranch({ name: "origin/main", is_remote: true, remote_name: "origin" }),
    makeBranch({ name: "upstream/feat/login", is_remote: true, remote_name: "upstream" }),
  ];

  it("filters to remote branches, excludes symbolic HEAD, and ranks exact matches first", () => {
    const all = remoteUpstreamCandidates(branches);
    expect(all.map((b) => b.name)).toEqual([
      "origin/main",
      "origin/release",
      "upstream/feat/login",
    ]);

    const filtered = remoteUpstreamCandidates(branches, "origin/release");
    expect(filtered.map((b) => b.name)).toEqual(["origin/release"]);
  });

  it("suggests origin/<branch> first, then any matching remote suffix", () => {
    const remotes = remoteUpstreamCandidates(branches);
    expect(suggestedUpstream("main", remotes)).toBe("origin/main");
    expect(suggestedUpstream("feat/login", remotes)).toBe("upstream/feat/login");
    expect(suggestedUpstream("unmatched", remotes)).toBeNull();
  });
});
