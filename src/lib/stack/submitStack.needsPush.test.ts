// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

  it("rewrites the remote only for a branch that left commits behind there", () => {
    const names = ["s/a", "s/b", "s/c", "s/d", "s/e"];
    const nodes = [node("main", null, ["s/a"]), ...names.map((name, i) => node(name, names[i - 1] ?? "main", names.slice(i + 1, i + 2)))];
    const plan = planStackPrChain(
      nodes,
      "main",
      [
        branch("s/a", { ahead_count: 2 }),
        branch("s/b", { ahead_count: 1, behind_count: 3, upstream: "team/s/b" }),
        branch("s/c", { behind_count: 4 }),
        branch("s/d", { ahead_count: 1, behind_count: 2, is_gone: true }),
        // Started from the default branch and still tracking it.
        branch("s/e", { ahead_count: 1, behind_count: 5, upstream: "origin/main" }),
      ],
      [],
    );
    expect(plan.items.map((item) => [item.branch, item.needsPush, item.rewrites])).toEqual([
      ["s/a", true, null],
      ["s/b", true, { remote: "team", dropped: 3 }],
      ["s/c", false, null],
      ["s/d", true, null],
      ["s/e", true, null],
    ]);
  });

  it("plans force-with-lease rewrites after an initial push sets upstream and an amend/restack diverges the stack", () => {
    const nodes = [
      node("main", null, ["feat/stack-a"]),
      node("feat/stack-a", "main", ["feat/stack-b"]),
      node("feat/stack-b", "feat/stack-a", []),
    ];

    // Before first push: no upstream is configured yet, so plain pushes publish each branch.
    const initialPlan = planStackPrChain(
      nodes,
      "main",
      [
        branch("feat/stack-a", { upstream: null, ahead_count: 1, behind_count: 0 }),
        branch("feat/stack-b", { upstream: null, ahead_count: 1, behind_count: 0 }),
      ],
      [],
    );
    expect(initialPlan.items.map((item) => [item.branch, item.needsPush, item.rewrites])).toEqual([
      ["feat/stack-a", true, null],
      ["feat/stack-b", true, null],
    ]);

    // After first push sets upstream with `-u` and a subsequent amend + restack rewrites both tips:
    // planStackPrChain populates `item.rewrites` so Submit Stack uses `--force-with-lease`.
    const restackedPlan = planStackPrChain(
      nodes,
      "main",
      [
        branch("feat/stack-a", { upstream: "origin/feat/stack-a", ahead_count: 1, behind_count: 1 }),
        branch("feat/stack-b", { upstream: "origin/feat/stack-b", ahead_count: 1, behind_count: 2 }),
      ],
      [],
    );
    expect(restackedPlan.items.map((item) => [item.branch, item.needsPush, item.rewrites])).toEqual([
      ["feat/stack-a", true, { remote: "origin", dropped: 1 }],
      ["feat/stack-b", true, { remote: "origin", dropped: 2 }],
    ]);
  });
});
