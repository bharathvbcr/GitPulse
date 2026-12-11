import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  bisectBadgesForOperation,
  bisectRunPanelRequest,
  formatBisectRemaining,
  requestBisectRunPanelOpen,
} from "./bisect";
import type { BisectInfo, RepoOperation } from "./operation";

function bisectInfo(overrides: Partial<BisectInfo> = {}): BisectInfo {
  return {
    start_ref: "main",
    current_commit: "1111111111111111111111111111111111111111",
    current_summary: "Midpoint commit",
    bad_ref: "2222222222222222222222222222222222222222",
    good_refs: ["3333333333333333333333333333333333333333"],
    skip_refs: ["4444444444444444444444444444444444444444"],
    remaining_commits: 7,
    remaining_steps: 3,
    completed_steps: 2,
    culprit: null,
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
    bisect: bisectInfo(),
    ...overrides,
  };
}

describe("bisectBadgesForOperation", () => {
  it("returns an empty map when no bisect is active", () => {
    expect(bisectBadgesForOperation(null).size).toBe(0);
    expect(
      bisectBadgesForOperation(bisectOp({ kind: "Merge", bisect: undefined })).size,
    ).toBe(0);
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
      bisect: bisectInfo({
        current_commit: "2222222222222222222222222222222222222222",
        bad_ref: "2222222222222222222222222222222222222222",
        good_refs: [],
        skip_refs: [],
        remaining_commits: 0,
        remaining_steps: 0,
        culprit: "2222222222222222222222222222222222222222",
      }),
    });
    const badges = bisectBadgesForOperation(op).get(
      "2222222222222222222222222222222222222222",
    );
    expect(badges?.map((b) => b.kind)).toEqual(["culprit", "bisect-head", "bad"]);
  });
});

describe("formatBisectRemaining", () => {
  it("formats culprit found state", () => {
    expect(
      formatBisectRemaining(
        bisectInfo({ culprit: "2222222222222222222222222222222222222222" }),
      ),
    ).toBe("First bad commit found");
  });

  it("formats remaining steps and commits with singular/plural grammar", () => {
    expect(formatBisectRemaining(bisectInfo())).toBe("~3 steps left · 7 commits");
    expect(
      formatBisectRemaining(bisectInfo({ remaining_steps: 1, remaining_commits: 1 })),
    ).toBe("~1 step left · 1 commit");
  });

  it("guides the user when good or bad boundary is still missing", () => {
    expect(
      formatBisectRemaining(
        bisectInfo({ good_refs: [], remaining_steps: null, remaining_commits: null }),
      ),
    ).toBe("Waiting for a good commit");
    expect(
      formatBisectRemaining(
        bisectInfo({ bad_ref: null, remaining_steps: null, remaining_commits: null }),
      ),
    ).toBe("Waiting for a bad commit");
    expect(
      formatBisectRemaining(
        bisectInfo({
          bad_ref: null,
          good_refs: [],
          remaining_steps: null,
          remaining_commits: null,
        }),
      ),
    ).toBe("Mark a bad commit and a good commit to begin");
  });
});

describe("requestBisectRunPanelOpen", () => {
  it("increments the request counter so BisectBar opens its run panel", () => {
    const before = get(bisectRunPanelRequest);
    requestBisectRunPanelOpen();
    expect(get(bisectRunPanelRequest)).toBe(before + 1);
  });
});
