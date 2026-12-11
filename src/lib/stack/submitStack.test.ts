import { describe, expect, it } from "vitest";
import {
  buildStackNavigationTable,
  planPostMergeSync,
  planStackPrChain,
  upsertStackNavigationBody,
} from "./submitStack";
import type { StackedBranchNode } from "./types";
import type { BranchInfo, StaleBranchInfo } from "../branches/types";
import type { PullRequestInfo } from "../github/types";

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

  it("renders zero _pending_ cells in Pass 2 and preserves author text outside nav markers", () => {
    const plan = planStackPrChain(NODES, "main", [], []);
    const links = new Map([
      ["feat/b1", { number: 201, url: "https://gitlab.com/acme/app/-/merge_requests/201" }],
      ["feat/b2", { number: 202, url: "https://gitlab.com/acme/app/-/merge_requests/202" }],
      ["feat/b3", { number: 203, url: "https://gitlab.com/acme/app/-/merge_requests/203" }],
    ]);

    const mrNav = buildStackNavigationTable(plan, "feat/b1", links, "MR");
    expect(mrNav).toContain("| # | Branch | Base | MR |");
    expect(mrNav).not.toContain("_pending_");
    expect(mrNav).toContain("[#201](https://gitlab.com/acme/app/-/merge_requests/201)");
    expect(mrNav).toContain("[#202](https://gitlab.com/acme/app/-/merge_requests/202)");
    expect(mrNav).toContain("[#203](https://gitlab.com/acme/app/-/merge_requests/203)");

    const existingAuthorBody = [
      "## Summary",
      "Keeps custom author notes.",
      "",
      "<!-- waylode:stack-nav:start -->",
      "stale table with _pending_",
      "<!-- waylode:stack-nav:end -->",
      "",
      "## Testing",
      "Ran cargo test.",
    ].join("\n");

    const updated = upsertStackNavigationBody(existingAuthorBody, mrNav);
    expect(updated).toContain("Keeps custom author notes.");
    expect(updated).toContain("Ran cargo test.");
    expect(updated).not.toContain("_pending_");
  });

  it("plans post-merge sync: detects merged root, cascades restack, and retargets surviving child PR", () => {
    const branches: BranchInfo[] = [
      {
        name: "main",
        is_current: false,
        is_remote: false,
        tip_commit_id: "000",
        ahead_count: 0,
        behind_count: 1,
        upstream: "origin/main",
        is_default: true,
        is_gone: false,
        last_commit_timestamp: 0,
        last_author: "a",
        last_summary: "s",
        commits_ahead_of_base: 0,
        commits_behind_base: 0,
        additions: 0,
        deletions: 0,
        files_changed: 0,
      },
      {
        name: "feat/b1",
        is_current: false,
        is_remote: false,
        tip_commit_id: "111",
        ahead_count: 0,
        behind_count: 0,
        upstream: "origin/feat/b1",
        is_default: false,
        is_gone: true,
        last_commit_timestamp: 0,
        last_author: "a",
        last_summary: "s",
        commits_ahead_of_base: 0,
        commits_behind_base: 1,
        additions: 0,
        deletions: 0,
        files_changed: 0,
      },
    ];
    const stale: StaleBranchInfo[] = [
      {
        name: "feat/b1",
        full_ref: "refs/heads/feat/b1",
        short_name: "feat/b1",
        remote_name: null,
        age_days: 1,
        severity: "fresh",
        is_merged: true,
        merged_by_tree: false,
        upstream_gone: true,
        is_remote: false,
        is_protected: false,
        is_wip: false,
        is_current_or_worktree: false,
        last_commit_sha: "111",
        last_commit_timestamp: 0,
        last_author: "a",
        last_summary: "s",
      },
    ];
    const openPrs: PullRequestInfo[] = [
      {
        number: 102,
        title: "B2",
        state: "OPEN",
        head_ref: "feat/b2",
        base_ref: "feat/b1",
        url: "https://github.com/o/r/pull/102",
        is_draft: false,
        ci_status: "success",
        created_at: "",
        updated_at: "",
        review_decision: "",
        first_review_at: "",
      },
    ];

    const plan = planPostMergeSync(NODES, "main", branches, stale, openPrs, {
      rebaseOntoRef: "origin/main",
      openPrsKnown: true,
    });
    expect(plan.mergedBranches).toEqual(["feat/b1"]);
    expect(plan.restackSteps).toEqual([
      { branch: "feat/b2", onto: "origin/main", forkPoint: "111" },
      { branch: "feat/b3", onto: "feat/b2", forkPoint: "222" },
    ]);
    expect(plan.retargetPrs).toEqual([
      { branch: "feat/b2", prNumber: 102, fromBase: "feat/b1", toBase: "main" },
    ]);
  });
});
