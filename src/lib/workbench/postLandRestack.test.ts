// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  askAndRestack,
  canRestack,
  describeLeftOut,
  describeMoved,
  describePlans,
  RESTACK_MODE_EXPLAINED,
  restacksToShow,
  restackStatusLabel,
  restackStatusTone,
  withRestacked,
  type PlannedMove,
  type RestackRecord,
  type RestackRequest,
  type RestackSteps,
  type StackRestackPlan,
  type PostLandRestackStep,
} from "./postLandRestack";

function step(branch: string, onto: string, over: Partial<PostLandRestackStep> = {}): PostLandRestackStep {
  return {
    branch,
    onto,
    fork_point: "f".repeat(40),
    old_tip: "a".repeat(40),
    new_tip: null,
    status: "suggested",
    note: null,
    ...over,
  };
}

function record(id: string, over: Partial<RestackRecord> = {}): RestackRecord {
  return {
    id,
    created_at_ms: 1,
    target_branch: "main",
    snapshot_ref: "refs/gitpulse/ops/1",
    finished: true,
    undone: false,
    interrupted: false,
    steps: [step("feat/a", "main", { status: "restacked", new_tip: "b".repeat(40) })],
    ...over,
  };
}

describe("post-land restack", () => {
  it("shows a policy refusal as a refusal, not as a failure or as done", () => {
    expect(restackStatusLabel("refused")).toBe("refused by policy");
    expect(restackStatusLabel("failed")).toBe("failed");
    expect(restackStatusTone("refused")).toBe("danger");
    expect(restackStatusTone("restacked")).toBe("ok");
  });

  it("lets a branch be restacked only once the one below it is", () => {
    const steps = [step("feat/a", "main"), step("feat/b", "feat/a")];
    expect(steps.map((s) => canRestack(s, steps))).toEqual([true, false]);
    const after = withRestacked(steps, "feat/a");
    expect(after.map((s) => canRestack(s, after))).toEqual([false, true]);
    expect(after[1]).toBe(steps[1]);
  });

  it("offers no restack for a branch that is protected or locked", () => {
    const kept = step("develop", "main", { status: "kept", note: "it is a protected branch" });
    expect(canRestack(kept, [kept])).toBe(false);
    expect(restackStatusLabel("kept")).toBe("never restacked");
  });

  it("offers interrupted restacks, and the latest one while it can be undone", () => {
    const crashed = record("2", { finished: false, interrupted: true });
    expect(restacksToShow([record("3"), crashed, record("1")], null).map((r) => r.id)).toEqual(["3", "2"]);
    expect(restacksToShow([record("3"), crashed], "3").map((r) => r.id)).toEqual(["2"]);
    expect(restacksToShow([record("3", { undone: true }), record("1")], null)).toEqual([]);
    const unmoved = [step("feat/a", "main", { status: "restacked", new_tip: "a".repeat(40) })];
    expect(restacksToShow([record("3", { steps: unmoved })], null)).toEqual([]);
  });

  it("names the branches that moved and the ones left where they were", () => {
    const moved = ["feat/a", "feat/b"].map((branch) => ({ branch, old_tip: "a", new_tip: "b" }));
    const left_out = [{ branch: "archive/a-old", why: "it is locked, or under archive/" }];
    const done = { branch: "feat/b", onto: "main", moved, left_out };
    expect(describeMoved(done)).toBe("Restacked feat/a, feat/b onto main.");
    expect(describeLeftOut(left_out)).toBe(
      "Left where they were: archive/a-old (it is locked, or under archive/).",
    );
    expect(describeMoved({ ...done, moved: [] })).toBe("feat/b is already on main.");
    expect(describeLeftOut([])).toBeNull();
  });

  it("says plainly that auto rewrites branches", () => {
    expect(RESTACK_MODE_EXPLAINED.auto).toMatch(/^Rewrites the branches/);
    expect(RESTACK_MODE_EXPLAINED.auto).toContain("without asking");
  });
});

function plan(branch: string, onto: string, over: Partial<StackRestackPlan> = {}): StackRestackPlan {
  return {
    branch,
    onto,
    onto_tip: "c".repeat(40),
    base: "d".repeat(40),
    moves: [{ branch, old_tip: `${branch}-tip` }],
    left_out: [],
    warnings: [],
    ...over,
  };
}

/** What a panel hands over, with a record of what was asked and what ran. */
function panel(plans: StackRestackPlan[], answer: boolean, over: Partial<RestackSteps> = {}) {
  const asked: string[] = [];
  const ran: Array<[string, PlannedMove[]]> = [];
  const steps: RestackSteps = {
    plan: async () => plans,
    confirm: async (message) => {
      expect(ran, "nothing runs before the answer").toEqual([]);
      asked.push(message);
      return answer;
    },
    restack: async (request, agreed) => {
      ran.push([request.branch, agreed]);
      const moved = agreed.map((move) => ({ ...move, new_tip: "new" }));
      return { branch: request.branch, onto: request.onto, moved, left_out: [] };
    },
    ...over,
  };
  return { asked, ran, steps };
}

const REQUESTS: RestackRequest[] = [
  { branch: "feat/b", onto: "main", fork_point: null },
  { branch: "feat/c", onto: "feat/b", fork_point: "b".repeat(40) },
];

describe("asking before a restack", () => {
  const plans = [
    plan("feat/b", "main", {
      moves: [
        { branch: "feat/unrecorded", old_tip: "u" },
        { branch: "feat/b", old_tip: "b" },
      ],
      left_out: [{ branch: "archive/a", why: "it is locked, or under archive/" }],
      warnings: ['Not copied: "a2 fix the parser".', "Git notes stay with the old commits."],
    }),
    plan("feat/c", "feat/b", { warnings: ["Git notes stay with the old commits."] }),
  ];

  it("shows every branch that moves, what is left out and what is lost, once each", () => {
    const text = describePlans(plans);
    expect(text).toContain("feat/unrecorded, feat/b onto main; feat/c onto feat/b");
    expect(text).toContain("archive/a (it is locked, or under archive/)");
    expect(text).toContain("a2 fix the parser");
    expect(text.match(/Git notes/g)).toHaveLength(1);
    // Not cut off after a few names: the one left out would move without being named.
    const many = Array.from({ length: 9 }, (_, i) => plan(`b${i}`, "main"));
    for (const { branch } of many) expect(describePlans(many)).toContain(branch);
  });

  it("changes nothing when the person says no", async () => {
    const { asked, ran, steps } = panel(plans, false);
    expect(await askAndRestack(REQUESTS, steps)).toEqual({ done: [], declined: true });
    expect(asked).toEqual([describePlans(plans)]);
    expect(ran).toEqual([]);
  });

  it("does what was shown after a yes, in order, and hands over exactly those moves", async () => {
    const { asked, ran, steps } = panel(plans, true);
    const { done, declined } = await askAndRestack(REQUESTS, steps);
    expect(declined).toBe(false);
    expect(asked).toHaveLength(1);
    expect(ran).toEqual([
      ["feat/b", plans[0].moves],
      ["feat/c", plans[1].moves],
    ]);
    expect(done.map((d) => d.branch)).toEqual(["feat/b", "feat/c"]);
  });

  it("neither asks nor runs when the plan is refused, as for a pushed branch", async () => {
    const refusal = new Error("'feat/c': it is already pushed, to origin/feat/c");
    const { asked, ran, steps } = panel(plans, true, { plan: () => Promise.reject(refusal) });
    await expect(askAndRestack(REQUESTS, steps)).rejects.toBe(refusal);
    const short = panel(plans.slice(0, 1), true);
    await expect(askAndRestack(REQUESTS, short.steps)).rejects.toThrow("incomplete");
    expect([asked, ran, short.asked, short.ran]).toEqual([[], [], [], []]);
  });

  it("stops at the first step that fails, and when the panel has moved on", async () => {
    const failing = panel(plans, true);
    const failed = askAndRestack(REQUESTS, {
      ...failing.steps,
      restack: () => Promise.reject(new Error("moved meanwhile")),
    });
    await expect(failed).rejects.toThrow("moved meanwhile");
    const left = panel(plans, true, { finished: () => false });
    expect((await askAndRestack(REQUESTS, left.steps)).done).toHaveLength(1);
    expect(left.ran).toHaveLength(1);
  });

  it("asks nothing when nothing would move", async () => {
    const none = [plan("feat/b", "main", { moves: [] })];
    const { asked, ran, steps } = panel(none, false);
    expect((await askAndRestack(REQUESTS.slice(0, 1), steps)).declined).toBe(false);
    expect(asked).toEqual([]);
    expect(ran).toEqual([["feat/b", []]]);
  });
});
