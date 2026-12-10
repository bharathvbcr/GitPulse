import { describe, expect, it } from "vitest";
import { bisectBadgesForOperation } from "./bisect";
import type { BisectState, RepoOperation } from "./operation";

function bisectState(overrides: Partial<BisectState> = {}): BisectState {
  return {
    start_ref: "main",
    current_oid: "1111111111111111111111111111111111111111",
    current_subject: "Midpoint commit",
    bad_ref: "2222222222222222222222222222222222222222",
    good_refs: ["3333333333333333333333333333333333333333"],
    skip_refs: ["4444444444444444444444444444444444444444"],
    remaining_commits: 7,
    estimated_steps_left: 3,
    first_bad_oid: null,
    log_entries: [],
    can_undo: true,
    ...overrides,
  };
}

function bisectOp(overrides: Partial<RepoOperation> = {}): RepoOperation {
  return {
    kind: "Bisect",
    current_step: 2,
    total_steps: 5,
    head_ref: "main",
    incoming_ref: "3333333..2222222",
    conflicted_paths: [],
    conflicted_total: 0,
    available: ["abort"],
    bisect: bisectState(),
    ...overrides,
  };
}

describe("bisectBadgesForOperation", () => {
  it("returns an empty map when no bisect is active", () => {
    expect(bisectBadgesForOperation(null).size).toBe(0);
    expect(bisectBadgesForOperation(bisectOp({ kind: "Merge", bisect: undefined })).size).toBe(0);
  });

  it("maps bad, good, skip, current HEAD, and culprit commits to inline badges", () => {
    const badges = bisectBadgesForOperation(bisectOp());

    expect(
      badges.get("1111111111111111111111111111111111111111")?.map((b) => [b.kind, b.label]),
    ).toEqual([["bisect-head", "bisect HEAD"]]);
    expect(
      badges.get("2222222222222222222222222222222222222222")?.map((b) => [b.kind, b.label]),
    ).toEqual([["bad", "bad"]]);
    expect(
      badges.get("3333333333333333333333333333333333333333")?.map((b) => [b.kind, b.label]),
    ).toEqual([["good", "good"]]);
    expect(
      badges.get("4444444444444444444444444444444444444444")?.map((b) => [b.kind, b.label]),
    ).toEqual([["skip", "skip"]]);
  });

  it("stacks culprit badge alongside other badges on the same commit", () => {
    const op = bisectOp({
      bisect: bisectState({
        current_oid: "2222222222222222222222222222222222222222",
        bad_ref: "2222222222222222222222222222222222222222",
        good_refs: [],
        skip_refs: [],
        remaining_commits: 0,
        estimated_steps_left: 0,
        first_bad_oid: "2222222222222222222222222222222222222222",
      }),
    });
    const badges = bisectBadgesForOperation(op).get("2222222222222222222222222222222222222222");
    expect(badges?.map((b) => b.kind)).toEqual(["culprit", "bisect-head", "bad"]);
  });
});
