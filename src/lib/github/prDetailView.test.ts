// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { arrangeChecks, checksSummary, newCommitsArrived, patchHeadState, preflightBlocks } from "./prDetailView";
import { webAddress } from "./webAddress";
import type { PrPreflightReport, PullRequestCheckRun } from "./types";

const check = (name: string, bucket: string): PullRequestCheckRun => ({
  name,
  bucket,
  status: "",
  conclusion: "",
  check_run_id: 1,
  workflow_run_id: null,
  is_actions_job: false,
  details_url: "",
  workflow_name: "",
});
const preflight = (over: Partial<PrPreflightReport> = {}): PrPreflightReport => ({
  verdict: "ready",
  number: 7,
  head_ref: "",
  base_ref: "",
  head_oid: "aaa",
  base_oid: "",
  working_tree_clean: true,
  dirty_files_count: 0,
  ci_note: { status: "missing", verdict: null, checked_by: null, verified_at: null, reason: null },
  mergeability: { state: "clean", conflict_paths: [], conflict_paths_total: 0, reason: null },
  collision_radar: { state: "clean", odb_conflicts: 0, claim_conflicts: 0, semantic_conflicts: 0, conflict_paths: [], truncated: false, reason: null },
  devmap_blast: { available: false, changed_files_count: 0, total_impacted: 0, affected_tests_count: 0, truncated: false, reason: null },
  ci_status: "success",
  failing_checks: [],
  pending_checks: [],
  warnings: [],
  blockers: [],
  ...over,
});

describe("checks", () => {
  const checks = [check("a", "pass"), check("b", "unknown"), check("c", "pending"), check("d", "fail"), check("e", "pass")];

  it("puts failing first, then running, then unclear, and only real passes among the folded", () => {
    const { attention, passing } = arrangeChecks(checks);
    expect(attention.map((row) => row.check.name)).toEqual(["d", "c", "b"]);
    expect(passing.map((row) => row.check.name)).toEqual(["a", "e"]);
  });

  it("gives same-named checks their own keys", () => {
    const { passing } = arrangeChecks([check("a", "pass"), check("a", "pass")]);
    expect(new Set(passing.map((row) => row.key)).size).toBe(2);
  });

  it("sums them up", () => {
    expect(checksSummary(checks)).toBe("1 failing, 1 running, 1 other, 2 passed");
  });
});

describe("preflightBlocks", () => {
  it("lets only a clean report for this head through", () => {
    expect(preflightBlocks(preflight(), "aaa")).toBe(false);
    expect(preflightBlocks(preflight(), "bbb")).toBe(true);
    expect(preflightBlocks(preflight({ verdict: "blocked" }), "aaa")).toBe(true);
    expect(preflightBlocks(preflight({ failing_checks: [check("a", "fail")] }), "aaa")).toBe(true);
  });
});

describe("newCommitsArrived", () => {
  it("announces a head the list saw after the read", () => {
    expect(newCommitsArrived("bbb", "aaa", "aaa")).toBe(true);
    expect(newCommitsArrived("aaa", "aaa", "aaa")).toBe(false);
  });

  it("does not announce the list's older head when the detail is the newer read", () => {
    expect(newCommitsArrived("aaa", "bbb", "aaa")).toBe(false);
  });

  it("says nothing without both heads", () => {
    expect(newCommitsArrived(undefined, "aaa", undefined)).toBe(false);
    expect(newCommitsArrived("aaa", "", undefined)).toBe(false);
  });
});

it("a patch without a head is unknown, not the same commit", () => {
  expect(patchHeadState("aaa", "aaa")).toBe("same");
  expect(patchHeadState("bbb", "aaa")).toBe("other");
  expect(patchHeadState("", "aaa")).toBe("unknown");
  expect(patchHeadState(undefined, "aaa")).toBe("unknown");
});

it("only web addresses are opened", () => {
  expect(webAddress("https://ci.example/1")).toBe("https://ci.example/1");
  expect(webAddress("javascript:alert(1)")).toBeNull();
  expect(webAddress("")).toBeNull();
});
