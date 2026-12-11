import { describe, expect, it } from "vitest";
import type { BranchInfo } from "../branches/types";
import { planStackPrChain } from "./submitStack";
import type { StackedBranchNode } from "./types";

const node = (branch_name: string, parent_branch_name: string | null, child_branch_names: string[]): StackedBranchNode => ({
  branch_name,
  tip_commit_id: branch_name,
  parent_branch_name,
  child_branch_names,
  commit_count_ahead_of_parent: 1,
});

const branch = (name: string, overrides: Partial<BranchInfo>): BranchInfo => ({
  name,
  is_current: false,
  is_remote: false,
  remote_name: null,
  tip_commit_id: name,
  ahead_count: 0,
  behind_count: 0,
  upstream: `origin/${name}`,
  is_default: false,
  is_gone: false,
  last_commit_timestamp: 0,
  last_author: "a",
  last_summary: "s",
  commits_ahead_of_base: 0,
  commits_behind_base: 0,
  additions: 0,
  deletions: 0,
  files_changed: 0,
  ...overrides,
});

describe("which stacked branches need a push before their PR", () => {
  it("pushes a branch with no upstream, one whose upstream is gone, or one ahead of it, and nothing else", () => {
    const nodes = [
      node("main", null, ["s/a"]),
      node("s/a", "main", ["s/b"]),
      node("s/b", "s/a", ["s/c"]),
      node("s/c", "s/b", ["s/d"]),
      node("s/d", "s/c", []),
    ];
    const plan = planStackPrChain(
      nodes,
      "main",
      [
        branch("s/a", {}),
        branch("s/b", { upstream: null }),
        branch("s/c", { is_gone: true }),
        branch("s/d", { ahead_count: 2 }),
      ],
      [],
    );
    expect(plan.items.map((item) => [item.branch, item.needsPush])).toEqual([
      ["s/a", false],
      ["s/b", true],
      ["s/c", true],
      ["s/d", true],
    ]);
  });

  it("classifies diverged branches (ahead and behind upstream) as force_with_lease", () => {
    const nodes = [
      node("main", null, ["s/a"]),
      node("s/a", "main", ["s/b"]),
      node("s/b", "s/a", ["s/c"]),
      node("s/c", "s/b", []),
    ];
    const plan = planStackPrChain(
      nodes,
      "main",
      [
        branch("s/a", { ahead_count: 0, behind_count: 0 }),
        branch("s/b", { ahead_count: 2, behind_count: 0 }),
        branch("s/c", { ahead_count: 2, behind_count: 1 }),
      ],
      [],
    );
    expect(plan.items.map((item) => [item.branch, item.needsPush, item.pushMode])).toEqual([
      ["s/a", false, "none"],
      ["s/b", true, "push"],
      ["s/c", true, "force_with_lease"],
    ]);
  });
});
