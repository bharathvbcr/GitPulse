// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  moveRebaseItem,
  rebasePlanProblem,
  seedRebasePlan,
  shouldReseed,
  shouldSeed,
  type PlannerAction,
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
  const plan = (...actions: Array<"Pick" | "Squash" | "Fixup" | "Drop" | "Reword">) =>
    actions.map((action, index) => ({ id: `c${index}00000000`, action }));

  it("refuses a squash or fixup with only drops (or nothing) before it", () => {
    expect(rebasePlanProblem(plan("Squash"))).toMatch(/squash/);
    expect(rebasePlanProblem(plan("Drop", "Squash"))).toMatch(/squash/);
    expect(rebasePlanProblem(plan("Drop", "Fixup"))).toMatch(/fixup/);
    expect(rebasePlanProblem(plan("Drop", "Drop", "Squash"))).toMatch(/squash/);
  });

  it("allows a fold into a kept commit, even across a drop", () => {
    expect(rebasePlanProblem(plan("Pick", "Squash"))).toBeNull();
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
