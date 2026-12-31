// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  buildStackNavigationTable,
  createdPullRequest,
  describeStackForcePush,
  fillStackTables,
  LEGACY_STACK_NAV_END,
  LEGACY_STACK_NAV_START,
  planStackPrChain,
  STACK_NAV_END,
  STACK_NAV_START,
  stackCreateAction,
  stackPushDestinations,
  stackRetargetAction,
  stackReadNote,
  stackSyncRefusal,
  upsertStackNavigationBody,
  type StackPrPlanItem,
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
    // A fork's branch of the same name is someone else's pull request.
    const fork = prs.map((pr) => ({ ...pr, is_cross_repository: true }));
    expect(planStackPrChain(NODES, "main", [], fork).items.every((i) => i.action === "create")).toBe(true);

    const nav = buildStackNavigationTable(plan, "feat/b2");
    expect(nav).toContain("| 1 | `feat/b1` | `main` | [#101](https://github.com/o/r/pull/101) |");
    expect(nav).toContain("| 2 | **→** `feat/b2` | `feat/b1` | [#102](https://github.com/o/r/pull/102) |");
    expect(nav).toContain("| 3 | `feat/b3` | `feat/b2` | _pending_ |");

    const merged = upsertStackNavigationBody("Implements B2.", nav);
    expect(merged).toContain("Implements B2.");
    expect(upsertStackNavigationBody(merged, nav)).toBe(merged);
  });

  it("reads the new pull request from what gh printed", () => {
    expect(createdPullRequest("https://github.com/o/r/pull/12\n")).toEqual({
      number: 12,
      url: "https://github.com/o/r/pull/12",
    });
    expect(createdPullRequest("done")).toBeNull();
  });

  describe("fillStackTables", () => {
    const plan = planStackPrChain(NODES, "main", [], []);
    const created = new Map(
      ([["feat/b1", 1], ["feat/b2", 2], ["feat/b3", 3]] as const).map(([branch, number]) => [
        branch as string,
        { number, url: `https://github.com/o/r/pull/${number}` },
      ]),
    );
    const opened = (branch: string) => upsertStackNavigationBody("", buildStackNavigationTable(plan, branch));

    it("puts every number into the tables that were opened with pending ones", async () => {
      const bodies: Record<number, string> = { 1: `Text\n\n${opened("feat/b1")}`, 2: opened("feat/b2"), 3: opened("feat/b3") };
      const edit = vi.fn(async (action: { number: number; body?: string }) => {
        bodies[action.number] = action.body ?? "";
      });
      const read = async (number: number) => ({ body: bodies[number] ?? "", body_truncated: false });
      const before = bodies[1];
      expect(await fillStackTables(plan, created, { read, edit })).toEqual({ updated: 3, failed: [] });
      expect(edit.mock.calls[0]?.[0]).toMatchObject({ kind: "edit", number: 1, expected_body: before });
      expect(bodies[1]).toContain("Text");
      expect(bodies[1]).toContain("[#3](https://github.com/o/r/pull/3)");
      expect(Object.values(bodies).join()).not.toContain("_pending_");
      // Up to date: nothing is sent again.
      expect(await fillStackTables(plan, created, { read, edit })).toEqual({ updated: 0, failed: [] });
    });

    it("does not cut a table short when the sync starts in the middle of the stack", async () => {
      const middle = planStackPrChain(NODES, "main", [], [], "feat/b2");
      const edit = vi.fn(async () => undefined);
      const read = async (number: number) => ({ body: opened(`feat/b${number}`), body_truncated: false });
      expect(await fillStackTables(middle, created, { read, edit })).toEqual({ updated: 0, failed: [] });
      expect(edit).not.toHaveBeenCalled();
      // A branch merged off the bottom is dropped, and one added on top is listed.
      const above = planStackPrChain(NODES.filter((node) => node.branch_name !== "feat/b1"), "main", [], [], "feat/b3");
      expect((await fillStackTables(above, created, { read, edit })).updated).toBe(2);
    });

    it("leaves a description alone when it has no table or was cut, and reports one it couldn't change", async () => {
      const edit = vi.fn(async () => {
        throw new Error("changed on GitHub");
      });
      const read = async (number: number) =>
        number === 1
          ? { body: "No table", body_truncated: false }
          : { body: opened(`feat/b${number}`), body_truncated: number === 2 };
      expect(await fillStackTables(plan, created, { read, edit })).toEqual({
        updated: 0,
        failed: ["#3: changed on GitHub"],
      });
      expect(edit).toHaveBeenCalledTimes(1);
    });
  });

  it("uses canonical GitPulse Labs stack markers and replaces legacy blocks cleanly", async () => {
    expect(STACK_NAV_START).toBe("<!-- waylode:stack -->");
    expect(STACK_NAV_END).toBe("<!-- /waylode:stack -->");

    const plan = planStackPrChain(NODES, "main", [], []);
    const created = new Map([
      ["feat/b1", { number: 1, url: "https://github.com/o/r/pull/1" }],
      ["feat/b2", { number: 2, url: "https://github.com/o/r/pull/2" }],
      ["feat/b3", { number: 3, url: "https://github.com/o/r/pull/3" }],
    ]);
    const canonical = buildStackNavigationTable(plan, "feat/b1", created);
    expect(canonical.startsWith("<!-- waylode:stack -->")).toBe(true);
    expect(canonical.endsWith("<!-- /waylode:stack -->")).toBe(true);

    const legacyBody = [
      "Intro paragraph.",
      "",
      LEGACY_STACK_NAV_START,
      "| # | Branch | Base | PR |",
      "| --- | --- | --- | --- |",
      "| 1 | `feat/b1` | `main` | _this PR_ |",
      "| 2 | `feat/b2` | `feat/b1` | _pending_ |",
      LEGACY_STACK_NAV_END,
      "",
      "Footer notes.",
    ].join("\n");

    const replaced = upsertStackNavigationBody(legacyBody, canonical);
    expect(replaced).toContain("Intro paragraph.");
    expect(replaced).toContain("Footer notes.");
    expect(replaced).not.toContain(LEGACY_STACK_NAV_START);
    expect(replaced).not.toContain(LEGACY_STACK_NAV_END);
    expect(replaced.match(/<!-- waylode:stack -->/g)).toHaveLength(1);
    expect(replaced).not.toContain("_pending_");

    // fillStackTables also migrates legacy blocks in place.
    const bodies: Record<number, string> = { 1: legacyBody };
    const edit = vi.fn(async (action: { number: number; body?: string }) => {
      bodies[action.number] = action.body ?? "";
    });
    const res = await fillStackTables(plan, created, {
      read: async (number) => ({ body: bodies[number] ?? "", body_truncated: false }),
      edit,
    });
    expect(res).toEqual({ updated: 1, failed: [] });
    expect(bodies[1]).not.toContain(LEGACY_STACK_NAV_START);
    expect(bodies[1]).toContain("<!-- waylode:stack -->");
    expect(bodies[1]).toContain("[#3](https://github.com/o/r/pull/3)");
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

describe("stack sync of rewritten branches", () => {
  const item = (branch: string, rewrites: StackPrPlanItem["rewrites"]): StackPrPlanItem => ({
    branch,
    baseBranch: "main",
    depth: 1,
    commitCountAhead: 1,
    existingPr: null,
    action: "create",
    needsPush: true,
    rewrites,
    suggestedTitle: branch,
  });
  const plain = { rootBranch: "main", items: [item("feat/a", null)] };
  const at = (remote: string) => ({ remote, url: `https://example.test/${remote}/app.git` });
  const rewritten = {
    rootBranch: "main",
    items: [item("feat/a", null), item("feat/b", { remote: "team", dropped: 1 }), item("feat/c", { remote: "origin", dropped: 3 })],
  };

  it("asks for a force push by name, and for nothing when a plain push will do", () => {
    expect(describeStackForcePush(plain)).toBeNull();
    const asked = describeStackForcePush(rewritten);
    expect(asked?.title).toBe("Force push 2 branches?");
    expect(asked?.message).toContain("team/feat/b: 1 commit there will be dropped");
    expect(asked?.message).toContain("origin/feat/c: 3 commits there will be dropped");
    expect(asked?.message).not.toContain("feat/a");
    expect(asked?.destructive).toBe(true);
  });

  it("runs a plan with rewritten branches only once the force push is on, or without pushing", () => {
    expect(stackSyncRefusal(rewritten, { push: true, force: false })).toContain("feat/b, feat/c no longer contain what");
    expect(stackSyncRefusal(rewritten, { push: true, force: true })).toBeNull();
    expect(stackSyncRefusal(rewritten, { push: false, force: false })).toBeNull();
    expect(stackSyncRefusal(plain, { push: true, force: false })).toBeNull();
  });

  it("opens each pull request from the remote its branch is pushed to", async () => {
    const published = { ...item("feat/d", null), needsPush: false };
    const plan = { rootBranch: "main", items: [...rewritten.items, published] };
    const asked = vi.fn(async (_branch: string, remote?: string) => at(remote ?? "fork"));
    const destinations = await stackPushDestinations(plan, asked);
    // With the URL, so that the push is refused once it would go anywhere else.
    expect(destinations.get("feat/a")).toEqual(at("fork"));
    // A force push goes to the remote it rewrites; the host can refuse it too.
    expect(asked.mock.calls).toEqual([
      ["feat/a", undefined],
      ["feat/b", "team"],
      ["feat/c", "origin"],
    ]);
    const actions = plan.items.map((each) =>
      stackCreateAction(plan, each, new Map(), { draft: false, pushedTo: destinations.get(each.branch)?.remote }),
    );
    expect(actions.map(({ head, head_remote }) => [head, head_remote])).toEqual([
      ["feat/a", "fork"],
      ["feat/b", "team"],
      ["feat/c", "origin"],
      ["feat/d", undefined],
    ]);
    expect(actions[0]).toMatchObject({ title: "feat/a", base: "main", draft: false });
    expect(actions[0].body).toContain(STACK_NAV_START);
  });

  it("moves an open pull request to its new base, and no other", () => {
    const existingPr = { number: 7, base_ref: "old" } as StackPrPlanItem["existingPr"];
    expect(stackRetargetAction({ ...item("feat/a", null), action: "update_base", existingPr })).toEqual({
      kind: "edit",
      number: 7,
      base: "main",
    });
    expect(stackRetargetAction({ ...item("feat/a", null), action: "in_sync", existingPr })).toBeNull();
    expect(stackRetargetAction(item("feat/a", null))).toBeNull();
  });

  it("tells every branch that would be refused at once, and the same refusal once", async () => {
    const plan = { rootBranch: "main", items: ["feat/a", "feat/b", "feat/c", "feat/d"].map((branch) => item(branch, null)) };
    const running = stackPushDestinations(plan, async (branch) => {
      if (branch === "feat/b") return at("origin");
      throw new Error(branch === "feat/a" ? "choose for feat/a" : "no remotes");
    });
    await expect(running).rejects.toThrow(/^choose for feat\/a\n\nno remotes$/);
  });
});
