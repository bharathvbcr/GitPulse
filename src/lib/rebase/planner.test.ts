import { describe, expect, it } from "vitest";
import {
  buildQuickRebaseRequest,
  computeHeadLineage,
  moveRebaseItem,
  rebasePlanProblem,
  seedRebasePlan,
  seedRebasePlanFromRange,
  shouldReseed,
  shouldSeed,
  type PlannerAction,
} from "./planner";
import planCases from "./planCases.json";
import type { VisualCommitRow } from "../canvas/GraphRenderer";

function row(id: string): VisualCommitRow {
  return {
    id,
    parent_ids: [],
    summary: `summary ${id}`,
    author_name: "a",
    author_email: "a@x",
    timestamp: 1,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: false,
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
  it("orders oldest-first and caps the window", () => {
    // Store history is newest-first; the plan must run oldest-first.
    const commits = ["c3", "c2", "c1"].map(row);
    const plan = seedRebasePlan(commits);
    expect(plan.map((p) => p.id)).toEqual(["c1", "c2", "c3"]);
    expect(plan.every((p) => p.action === "Pick")).toBe(true);
  });

  it("caps at the window size keeping the newest commits", () => {
    // c0 is newest … c19 is oldest.
    const commits = Array.from({ length: 20 }, (_, i) => row(`c${i}`));
    const plan = seedRebasePlan(commits, 12);
    expect(plan).toHaveLength(12);
    expect(plan[0]?.id).toBe("c11");
    expect(plan[11]?.id).toBe("c0");
  });

  it("empty history seeds an empty plan", () => {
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

describe("Edit action, range seeding, and HEAD lineage helpers", () => {
  it("treats Edit as a kept commit in rebasePlanProblem", () => {
    expect(
      rebasePlanProblem([
        { id: "c1000000", action: "Edit" },
        { id: "c2000000", action: "Squash" },
      ]),
    ).toBeNull();
    expect(
      rebasePlanProblem([
        { id: "c1000000", action: "Drop" },
        { id: "c2000000", action: "Edit" },
        { id: "c3000000", action: "Fixup" },
      ]),
    ).toBeNull();
  });

  it("seeds all 25 commits from backend range without slicing to 12 and applies preseed", () => {
    const range = Array.from({ length: 25 }, (_, i) => ({
      id: `commit-${i}`,
      summary: `msg ${i}`,
    }));
    const items = seedRebasePlanFromRange(range, { commitId: "commit-18", action: "Edit" });
    expect(items).toHaveLength(25);
    expect(items[0]?.id).toBe("commit-0");
    expect(items[24]?.id).toBe("commit-24");
    expect(items[18]?.action).toBe("Edit");
    expect(items[17]?.action).toBe("Pick");
  });

  it("computes HEAD lineage and builds quick-rebase requests accurately", () => {
    const c0 = { id: "c0000000", summary: "root", parent_ids: [] };
    const c1 = { id: "c1111111", summary: "base", parent_ids: ["c0000000"] };
    const c2 = { id: "c2222222", summary: "mid", parent_ids: ["c1111111"] };
    const c3 = { id: "c3333333", summary: "head", parent_ids: ["c2222222"] };
    const side = { id: "s9999999", summary: "other branch", parent_ids: ["c1111111"] };
    const commits = [c3, side, c2, c1, c0];
    const byId = new Map(commits.map((c) => [c.id, c]));

    const lineage = computeHeadLineage(commits, "c3333333");
    expect(lineage.has("c3333333")).toBe(true);
    expect(lineage.has("c2222222")).toBe(true);
    expect(lineage.has("c1111111")).toBe(true);
    expect(lineage.has("c0000000")).toBe(true);
    expect(lineage.has("s9999999")).toBe(false);

    expect(buildQuickRebaseRequest(c3, "Interactive", byId, "c3333333")).toBeNull();
    expect(buildQuickRebaseRequest(c1, "Interactive", byId, "c3333333")).toEqual({
      onto: "c1111111",
      ontoLabel: "c1111111 — base",
    });
    expect(buildQuickRebaseRequest(c3, "Edit", byId, "c3333333")).toEqual({
      onto: "c2222222",
      ontoLabel: "c2222222 — mid",
      preseed: { commitId: "c3333333", action: "Edit" },
    });
    expect(buildQuickRebaseRequest(c3, "Squash", byId, "c3333333")).toEqual({
      onto: "c1111111",
      ontoLabel: "c1111111 — base",
      preseed: { commitId: "c3333333", action: "Squash" },
    });
    expect(buildQuickRebaseRequest(c1, "Squash", byId, "c3333333")).toBeNull();
  });
});
