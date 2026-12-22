// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  canRestack,
  describeLeftOut,
  describeMoved,
  RESTACK_MODE_EXPLAINED,
  restacksToShow,
  restackStatusLabel,
  restackStatusTone,
  withRestacked,
  type RestackRecord,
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
