// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { pullRequestForBranch, pullRequestForCommit, pullRequestsByHead } from "./pullRequestMatch";
import type { PullRequestInfo } from "./types";

const pr = (over: Partial<PullRequestInfo> = {}): PullRequestInfo => ({
  number: 1, title: "t", state: "OPEN", head_ref: "feat", base_ref: "main", url: "u", is_draft: false,
  ci_status: "success", created_at: "", updated_at: "", review_decision: "", first_review_at: "", ...over,
});

describe("pullRequestForBranch", () => {
  it("matches this repository's open pull requests only", () => {
    expect(pullRequestForBranch(pullRequestsByHead([pr()]), { name: "feat" })?.number).toBe(1);
    expect(pullRequestForBranch(pullRequestsByHead([pr({ is_cross_repository: true })]), { name: "feat" })).toBeNull();
    expect(pullRequestForBranch(pullRequestsByHead([pr({ state: "MERGED" }), pr({ state: "closed" })]), { name: "feat" })).toBeNull();
    expect(pullRequestForBranch(pullRequestsByHead([pr()]), null)).toBeNull();
  });

  it("follows an upstream of another name, and a remote branch row", () => {
    const heads = pullRequestsByHead([pr({ head_ref: "feature/fix" })]);
    expect(pullRequestForBranch(heads, { name: "fix", upstream: "origin/feature/fix" })?.number).toBe(1);
    expect(pullRequestForBranch(heads, { name: "origin/feature/fix", is_remote: true })?.number).toBe(1);
    expect(pullRequestForBranch(heads, { name: "fix" })).toBeNull();
  });

  it("does not give a branch cut from the default branch the default branch's own pull request", () => {
    const heads = pullRequestsByHead([pr({ head_ref: "main", base_ref: "release" })]);
    expect(pullRequestForBranch(heads, { name: "fix", upstream: "origin/main" }, { defaultBranch: "main" })).toBeNull();
    expect(pullRequestForBranch(heads, { name: "main", upstream: "origin/main" }, { defaultBranch: "main" })?.number).toBe(1);
  });

  it("gives a stacked branch its own pull request, never that of the branch it was cut from", () => {
    const part2 = { name: "part-2", upstream: "origin/part-1" };
    const both = pullRequestsByHead([pr({ number: 10, head_ref: "part-1" }), pr({ number: 11, head_ref: "part-2" })]);
    expect(pullRequestForBranch(both, part2)?.number).toBe(11);
    const first = pullRequestsByHead([pr({ number: 10, head_ref: "part-1" })]);
    expect(pullRequestForBranch(first, part2, { branchNames: new Set(["part-1", "part-2"]) })).toBeNull();
    // No local part-1: pushed under its own name, or with work of its own.
    expect(pullRequestForBranch(first, part2, { branchNames: new Set(["part-2", "origin/part-2"]) })).toBeNull();
    expect(pullRequestForBranch(first, { ...part2, ahead_count: 2 })).toBeNull();
  });

  it("does not match a branch of a remote the pull requests were not read from", () => {
    const heads = pullRequestsByHead([pr({ head_ref: "develop" })]);
    const scope = { remote: "origin" };
    expect(pullRequestForBranch(heads, { name: "alice/develop", is_remote: true }, scope)).toBeNull();
    expect(pullRequestForBranch(heads, { name: "develop", upstream: "alice/develop" }, scope)).toBeNull();
    expect(pullRequestForBranch(heads, { name: "origin/develop", is_remote: true }, scope)?.number).toBe(1);
    expect(pullRequestForBranch(heads, { name: "team/up/develop", is_remote: true }, { remote: "team/up" })?.number).toBe(1);
  });
});

describe("pullRequestForCommit", () => {
  it("matches a head commit exactly, and never an absent one", () => {
    expect(pullRequestForCommit([pr({ head_oid: "abc" })], "abc")?.number).toBe(1);
    expect(pullRequestForCommit([pr({ head_oid: "" })], "")).toBeNull();
    expect(pullRequestForCommit([pr({ head_oid: "abc" })], "ab")).toBeNull();
  });
});
