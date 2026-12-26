// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildStackNavigationTable,
  planStackPrChain,
  stackReadNote,
  upsertStackNavigationBody,
} from "./submitStack";
import type { StackedBranchNode } from "./types";
import type { PullRequestInfo } from "../github/types";
import { pullRequestFixture } from "../github/pullRequestFixture";

const NODES: StackedBranchNode[] = [
  {
    branch_name: "main",
    tip_commit_id: "000",
    parent_branch_name: null,
    child_branch_names: ["feat/b1"],
    commit_count_ahead_of_parent: 0,
  },
  {
    branch_name: "feat/b1",
    tip_commit_id: "111",
    parent_branch_name: "main",
    child_branch_names: ["feat/b2"],
    commit_count_ahead_of_parent: 2,
  },
  {
    branch_name: "feat/b2",
    tip_commit_id: "222",
    parent_branch_name: "feat/b1",
    child_branch_names: ["feat/b3"],
    commit_count_ahead_of_parent: 1,
  },
  {
    branch_name: "feat/b3",
    tip_commit_id: "333",
    parent_branch_name: "feat/b2",
    child_branch_names: [],
    commit_count_ahead_of_parent: 3,
  },
];

describe("submitStack", () => {
  it("computes chained base branches and create/update/in_sync actions", () => {
    const prs: PullRequestInfo[] = [
      {
        number: 101,
        title: "B1 base",
        state: "OPEN",
        head_ref: "feat/b1",
        base_ref: "main",
        url: "https://github.com/o/r/pull/101",
        is_draft: false,
        ci_status: "success",
        created_at: "",
        updated_at: "",
        review_decision: "",
        first_review_at: "",
      },
      {
        number: 102,
        title: "B2 moved",
        state: "OPEN",
        head_ref: "feat/b2",
        base_ref: "main",
        url: "https://github.com/o/r/pull/102",
        is_draft: false,
        ci_status: "pending",
        created_at: "",
        updated_at: "",
        review_decision: "",
        first_review_at: "",
      },
    ];

    const plan = planStackPrChain(NODES, "main", [], prs);
    expect(plan.rootBranch).toBe("main");
    expect(plan.items.map((i) => [i.branch, i.baseBranch, i.action])).toEqual([
      ["feat/b1", "main", "in_sync"],
      ["feat/b2", "feat/b1", "update_base"],
      ["feat/b3", "feat/b2", "create"],
    ]);

    const nav = buildStackNavigationTable(plan, "feat/b2");
    expect(nav).toContain("| 1 | `feat/b1` | `main` | [#101](https://github.com/o/r/pull/101) |");
    expect(nav).toContain("| 2 | **→** `feat/b2` | `feat/b1` | [#102](https://github.com/o/r/pull/102) |");
    expect(nav).toContain("| 3 | `feat/b3` | `feat/b2` | _pending_ |");

    const merged = upsertStackNavigationBody("Implements B2.", nav);
    expect(merged).toContain("Implements B2.");
    expect(upsertStackNavigationBody(merged, nav)).toBe(merged);
  });

  it("does not take a fork's pull request as this branch's own", () => {
    const fork = pullRequestFixture({ number: 9, head_ref: "feat/b1", base_ref: "main", is_cross_repository: true });
    const plan = planStackPrChain(NODES, "main", [], [fork]);
    expect(plan.items[0]).toMatchObject({ branch: "feat/b1", action: "create", existingPr: null });
  });
});

describe("stackReadNote", () => {
  const read = { available: true, error: null, prs_error: null, prs_truncated: false, pull_requests: [] };

  it("is silent only when every open pull request was read", () => {
    expect(stackReadNote(read)).toBeNull();
  });

  it("reports a read that failed inside a resolved context", () => {
    // `gh` failures resolve with an empty list, which plans every branch as "create".
    expect(stackReadNote({ ...read, available: false, error: "rate limited." })).toBe(
      'Couldn\'t read this repository\'s open pull requests: rate limited. A branch marked "create PR" may already have one.',
    );
    expect(stackReadNote({ ...read, available: false })).toContain("Couldn't read");
    expect(stackReadNote({ ...read, prs_error: "bad JSON" })).toContain("bad JSON");
  });

  it("reports a thrown read and a truncated one", () => {
    expect(stackReadNote(null, "offline")).toContain("offline");
    expect(stackReadNote({ ...read, prs_truncated: true })).toContain("there are more");
  });
});
