import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { groupBranches } from "../branches/groupBranches";
import { parseTagList, type BranchInfo } from "../branches/types";

const branchListSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "BranchList.svelte"),
  "utf8",
);

function makeRemoteBranches(count: number): BranchInfo[] {
  return Array.from({ length: count }, (_, idx) => {
    const num = String(idx + 1).padStart(3, "0");
    return {
      name: `origin/feature/branch-${num}`,
      is_head: false,
      is_remote: true,
      upstream: null,
      ahead: 0,
      behind: 0,
      commit_oid: `oid-${num}`,
      commit_summary: `Commit ${num}`,
      commit_timestamp: 1_700_000_000 + idx,
    };
  });
}

describe("BranchList remote branches & tag pagination regressions", () => {
  it("groups all 533 remote branches uncapped (regression for gp-remote-branch-50-cap)", () => {
    const remotes = makeRemoteBranches(533);
    const local: BranchInfo = {
      name: "main",
      is_head: true,
      is_remote: false,
      upstream: "origin/main",
      ahead: 0,
      behind: 0,
      commit_oid: "oid-main",
      commit_summary: "Initial commit",
      commit_timestamp: 1_700_001_000,
    };

    const sections = groupBranches([local, ...remotes]);
    const localSection = sections.find((s) => s.kind === "local");
    const remoteSection = sections.find((s) => s.kind === "remote");
    expect(localSection?.branchCount).toBe(1);
    expect(remoteSection?.branchCount).toBe(533);
  });

  it("parses TagList total_count and next_cursor for paginated tag lists", () => {
    const parsed = parseTagList({
      tags: Array.from({ length: 400 }, (_, i) => ({
        name: `v0.0.${i}`,
        commit_id: `oid-${i}`,
        message: null,
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        compared_to: null,
      })),
      truncated: true,
      total_count: 620,
      next_cursor: "400",
    });

    expect(parsed.failed).toBe(false);
    expect(parsed.tags).toHaveLength(400);
    expect(parsed.truncated).toBe(true);
    expect(parsed.total_count).toBe(620);
    expect(parsed.next_cursor).toBe("400");
  });

  it("wires true tag totals, Load more tags action, and fail-closed error in BranchList.svelte", () => {
    expect(branchListSource).toContain("$repoStore.tagsTotal");
    expect(branchListSource).toContain("$repoStore.tagsNextCursor");
    expect(branchListSource).toContain("$repoStore.tagsLoadMoreError");
    expect(branchListSource).toContain("repoStore.loadMoreTags()");
    expect(branchListSource).toContain("Load more tags");
  });
});
