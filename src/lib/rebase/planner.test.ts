// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  autosquashRebasePlan,
  moveRebaseItem,
  rebasePlanProblem,
  seedRebasePlan,
  shouldReseed,
  shouldSeed,
  type PlannerAction,
  type PlannerItem,
  type RebaseRangeCommit,
} from "./planner";
import planCases from "./planCases.json";

function rangeCommit(id: string): RebaseRangeCommit {
  return {
    id,
    summary: `summary ${id}`,
  };
}

describe("rebasePlanProblem against the table the backend and real git are also held to", () => {
  it.each(planCases)("$plan", ({ plan, accepted }) => {
    const items = plan.map((action, index) => ({ id: `c${index}00000000`, action: action as PlannerAction }));
    expect(rebasePlanProblem(items) === null).toBe(accepted);
  });
});

describe("rebasePlanProblem", () => {
  const plan = (...actions: Array<"Pick" | "Squash" | "Fixup" | "FixupAmend" | "Drop" | "Reword">) =>
    actions.map((action, index) => ({ id: `c${index}00000000`, action }));

  it("refuses a squash or fixup with only drops (or nothing) before it", () => {
    expect(rebasePlanProblem(plan("Squash"))).toMatch(/squash/);
    expect(rebasePlanProblem(plan("Drop", "Squash"))).toMatch(/squash/);
    expect(rebasePlanProblem(plan("Drop", "Fixup"))).toMatch(/fixup/);
    expect(rebasePlanProblem(plan("FixupAmend"))).toMatch(/fixup/);
    expect(rebasePlanProblem(plan("Drop", "FixupAmend"))).toMatch(/fixup/);
    expect(rebasePlanProblem(plan("Drop", "Drop", "Squash"))).toMatch(/squash/);
  });

  it("allows a fold into a kept commit, even across a drop", () => {
    expect(rebasePlanProblem(plan("Pick", "Squash"))).toBeNull();
    expect(rebasePlanProblem(plan("Pick", "FixupAmend"))).toBeNull();
    expect(rebasePlanProblem(plan("Pick", "Drop", "FixupAmend"))).toBeNull();
    expect(rebasePlanProblem(plan("Pick", "Drop", "Squash"))).toBeNull();
    expect(rebasePlanProblem(plan("Reword", "Fixup"))).toBeNull();
    expect(rebasePlanProblem(plan("Drop", "Pick", "Fixup"))).toBeNull();
    expect(rebasePlanProblem(plan("Pick", "Drop", "Drop"))).toBeNull();
    expect(rebasePlanProblem([])).toBeNull();
  });
});

describe("seedRebasePlan", () => {
  it("preserves oldest-first range order and defaults every step to Pick", () => {
    const commits = ["c1", "c2", "c3"].map(rangeCommit);
    const plan = seedRebasePlan(commits);
    expect(plan.map((p) => p.id)).toEqual(["c1", "c2", "c3"]);
    expect(plan.map((p) => p.summary)).toEqual(["summary c1", "summary c2", "summary c3"]);
    expect(plan.every((p) => p.action === "Pick")).toBe(true);
  });

  it("does not truncate ranges longer than 12 commits", () => {
    const commits = Array.from({ length: 25 }, (_, i) => rangeCommit(`c${i}`));
    const plan = seedRebasePlan(commits);
    expect(plan).toHaveLength(25);
    expect(plan[0]?.id).toBe("c0");
    expect(plan[24]?.id).toBe("c24");
  });

  it("empty range seeds an empty plan", () => {
    expect(seedRebasePlan([])).toEqual([]);
  });
});

describe("shouldSeed", () => {
  it("seeds only on the closed-to-open transition", () => {
    expect(shouldSeed(true, false)).toBe(true);
    expect(shouldSeed(true, true)).toBe(false);
    expect(shouldSeed(false, true)).toBe(false);
    expect(shouldSeed(false, false)).toBe(false);
  });
});

describe("shouldReseed", () => {
  it("follows history changes only while the plan is pristine", () => {
    expect(
      shouldReseed({
        isOpen: true,
        wasOpen: true,
        dirty: false,
        currentSignature: "a,b",
        seededSignature: "a",
      })
    ).toBe(true);
    expect(
      shouldReseed({
        isOpen: true,
        wasOpen: true,
        dirty: true,
        currentSignature: "a,b",
        seededSignature: "a",
      })
    ).toBe(false);
  });

  it("an identical signature never reseeds, even pristine", () => {
    expect(
      shouldReseed({
        isOpen: true,
        wasOpen: true,
        dirty: false,
        currentSignature: "a,b",
        seededSignature: "a,b",
      })
    ).toBe(false);
  });

  it("a closed dialog never reseeds", () => {
    expect(
      shouldReseed({
        isOpen: false,
        wasOpen: true,
        dirty: false,
        currentSignature: "z",
        seededSignature: "a",
      })
    ).toBe(false);
  });
});

describe("moveRebaseItem", () => {
  const sample = () => [
    { id: "c1", action: "Pick" as PlannerAction },
    { id: "c2", action: "Reword" as PlannerAction },
    { id: "c3", action: "Pick" as PlannerAction },
  ];

  it("moves a commit up or down without mutating the original array", () => {
    const items = sample();
    const movedUp = moveRebaseItem(items, 1, -1);
    expect(movedUp.map((i) => i.id)).toEqual(["c2", "c1", "c3"]);
    expect(items.map((i) => i.id)).toEqual(["c1", "c2", "c3"]);

    const movedDown = moveRebaseItem(movedUp, 1, 1);
    expect(movedDown.map((i) => i.id)).toEqual(["c2", "c3", "c1"]);
  });

  it("returns the same array reference at bounds or invalid indices", () => {
    const items = sample();
    expect(moveRebaseItem(items, 0, -1)).toBe(items);
    expect(moveRebaseItem(items, 2, 1)).toBe(items);
    expect(moveRebaseItem(items, -1, 1)).toBe(items);
    expect(moveRebaseItem(items, 99, -1)).toBe(items);
  });
});

describe("autosquashRebasePlan", () => {
  const item = (id: string, summary: string, action: PlannerAction = "Pick"): PlannerItem => ({
    id,
    summary,
    action,
  });

  it("reorders fixup! and squash! commits after their target and preserves relative order of earlier folds", () => {
    const input = [
      item("11111111aaaa", "feat: auth"),
      item("22222222bbbb", "docs: readme"),
      item("33333333cccc", "fixup! feat: auth"),
      item("44444444dddd", "squash! feat: auth"),
      item("55555555eeee", " fixup!  docs: readme"),
    ];
    const out = autosquashRebasePlan(input);
    expect(out.map((c) => [c.id, c.action])).toEqual([
      ["11111111aaaa", "Pick"],
      ["33333333cccc", "Fixup"],
      ["44444444dddd", "Squash"],
      ["22222222bbbb", "Pick"],
      ["55555555eeee", "Fixup"],
    ]);
    expect(rebasePlanProblem(out)).toBeNull();
    // Does not mutate input
    expect(input.map((c) => [c.id, c.action])).toEqual([
      ["11111111aaaa", "Pick"],
      ["22222222bbbb", "Pick"],
      ["33333333cccc", "Pick"],
      ["44444444dddd", "Pick"],
      ["55555555eeee", "Pick"],
    ]);
  });

  it("handles chained fixup!/squash! prefixes and matches earliest prior commit", () => {
    const input = [
      item("aaaa0001", "feat: login"),
      item("aaaa0002", "feat: login v2"),
      item("aaaa0003", "fixup! feat: login"),
      item("aaaa0004", "chore: lint"),
      item("aaaa0005", "squash! fixup! feat: login"),
      item("aaaa0006", "fixup! fixup! feat: login"),
    ];
    const out = autosquashRebasePlan(input);
    expect(out.map((c) => [c.id, c.action])).toEqual([
      ["aaaa0001", "Pick"],
      ["aaaa0003", "Fixup"],
      ["aaaa0005", "Squash"],
      ["aaaa0006", "Fixup"],
      ["aaaa0002", "Pick"],
      ["aaaa0004", "Pick"],
    ]);
    expect(rebasePlanProblem(out)).toBeNull();
  });

  it("matches OID prefix targets as well as subject prefix targets", () => {
    const input = [
      item("deadbeef1234567890", "refactor: parser"),
      item("cafebabe0987654321", "test: parser"),
      item("000011112222333344", "fixup! deadbeef"),
      item("999988887777666655", "squash! test: par"),
    ];
    const out = autosquashRebasePlan(input);
    expect(out.map((c) => [c.id, c.action])).toEqual([
      ["deadbeef1234567890", "Pick"],
      ["000011112222333344", "Fixup"],
      ["cafebabe0987654321", "Pick"],
      ["999988887777666655", "Squash"],
    ]);
    expect(rebasePlanProblem(out)).toBeNull();
  });

  it("leaves unmatched fixup!/squash! commits in place as Pick so the plan remains valid", () => {
    const input = [
      item("c1000000", "fixup! nonexistent target"),
      item("c2000000", "feat: real commit"),
      item("c3000000", "squash! future commit"),
      item("c4000000", "future commit"),
    ];
    const out = autosquashRebasePlan(input);
    expect(out.map((c) => [c.id, c.action])).toEqual([
      ["c1000000", "Pick"],
      ["c2000000", "Pick"],
      ["c3000000", "Pick"],
      ["c4000000", "Pick"],
    ]);
    expect(rebasePlanProblem(out)).toBeNull();
  });

  it("groups amend! commits as FixupAmend after their target, including chained prefixes and OID targets", () => {
    const input = [
      item("11111111aaaa", "feat: auth"),
      item("22222222bbbb", "docs: readme"),
      item("33333333cccc", "amend! feat: auth"),
      item("44444444dddd", "fixup! amend! feat: auth"),
      item("55555555eeee", "amend! 22222222"),
      item("66666666ffff", "amend! nonexistent target"),
    ];
    const out = autosquashRebasePlan(input);
    expect(out.map((c) => [c.id, c.action])).toEqual([
      ["11111111aaaa", "Pick"],
      ["33333333cccc", "FixupAmend"],
      ["44444444dddd", "Fixup"],
      ["22222222bbbb", "Pick"],
      ["55555555eeee", "FixupAmend"],
      ["66666666ffff", "Pick"],
    ]);
    expect(rebasePlanProblem(out)).toBeNull();
  });
});
