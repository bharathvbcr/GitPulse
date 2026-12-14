import { describe, expect, it } from "vitest";
import type { PullRequestRead } from "./pullRequestReads";
import type { PullRequestInfo } from "./types";
import {
  indexPullRequestsByBranch,
  lookupBranchPullRequest,
  prBadgeMeta,
  repoSlugFromPrUrl,
  summarizeRepoPullRequests,
} from "./prLookup";

function pr(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 42,
    title: "Add passive PR badges",
    state: "OPEN",
    head_ref: "feat/pr-badges",
    base_ref: "main",
    url: "https://github.com/acme/waylode/pull/42",
    is_draft: false,
    ci_status: "success",
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T11:00:00Z",
    review_decision: "APPROVED",
    first_review_at: "2026-12-10T10:30:00Z",
    is_cross_repository: false,
    ...overrides,
  };
}

describe("indexPullRequestsByBranch", () => {
  it("indexes open same-repo PRs by head_ref and skips closed, merged, and fork PRs", () => {
    const map = indexPullRequestsByBranch([
      pr({ number: 1, head_ref: "feat/a" }),
      pr({ number: 2, head_ref: "feat/closed", state: "CLOSED" }),
      pr({ number: 3, head_ref: "feat/merged", state: "MERGED" }),
      pr({ number: 4, head_ref: "feat/fork", is_cross_repository: true }),
      pr({ number: 5, head_ref: "feat/a", title: "duplicate head" }),
    ]);

    expect(map.size).toBe(1);
    expect(map.get("feat/a")?.number).toBe(1);
    expect(map.has("feat/closed")).toBe(false);
    expect(map.has("feat/merged")).toBe(false);
    expect(map.has("feat/fork")).toBe(false);
  });
});

describe("lookupBranchPullRequest", () => {
  it("returns null when read is absent or branch has no open PR", () => {
    expect(lookupBranchPullRequest(undefined, "feat/a")).toBeNull();
    const read: PullRequestRead = { prs: [pr({ head_ref: "feat/a" })], at: 1000 };
    expect(lookupBranchPullRequest(read, null)).toBeNull();
    expect(lookupBranchPullRequest(read, "main")).toBeNull();
    expect(lookupBranchPullRequest(read, "feat/a")?.number).toBe(42);
  });
});

describe("prBadgeMeta", () => {
  it("prioritizes danger over warn over ok", () => {
    const now = 60_000 * 10;
    const failing = prBadgeMeta(pr({ ci_status: "failure", review_decision: "APPROVED" }), 60_000 * 5, now);
    expect(failing.tone).toBe("danger");
    expect(failing.text).toBe("#42");
    expect(failing.label).toContain("checks failing");

    const changes = prBadgeMeta(pr({ ci_status: "success", review_decision: "CHANGES_REQUESTED" }), 60_000 * 5, now);
    expect(changes.tone).toBe("danger");
    expect(changes.reviewLabel).toBe("changes requested");

    const pending = prBadgeMeta(pr({ ci_status: "pending", review_decision: "" }), 60_000 * 5, now);
    expect(pending.tone).toBe("warn");

    const clean = prBadgeMeta(pr({ ci_status: "success", review_decision: "APPROVED" }), 60_000 * 5, now);
    expect(clean.tone).toBe("ok");
  });
});

describe("summarizeRepoPullRequests", () => {
  it("returns null for an unread repository (truthful absence)", () => {
    expect(summarizeRepoPullRequests(undefined)).toBeNull();
  });

  it("summarizes an empty read as zero open PRs with neutral tone", () => {
    const summary = summarizeRepoPullRequests({ prs: [], at: 1000 });
    expect(summary).toEqual({
      open: 0,
      failing: 0,
      pending: 0,
      changesRequested: 0,
      approved: 0,
      draft: 0,
      tone: "neutral",
      prs: [],
    });
  });

  it("counts failing, pending, draft, and review decisions across open PRs", () => {
    const summary = summarizeRepoPullRequests({
      at: 5000,
      prs: [
        pr({ number: 1, ci_status: "failure", review_decision: "CHANGES_REQUESTED" }),
        pr({ number: 2, ci_status: "pending", review_decision: "", is_draft: true }),
        pr({ number: 3, ci_status: "success", review_decision: "APPROVED" }),
        pr({ number: 4, state: "MERGED", ci_status: "failure" }),
      ],
    });
    expect(summary).not.toBeNull();
    expect(summary?.open).toBe(3);
    expect(summary?.failing).toBe(1);
    expect(summary?.pending).toBe(1);
    expect(summary?.changesRequested).toBe(1);
    expect(summary?.approved).toBe(1);
    expect(summary?.draft).toBe(1);
    expect(summary?.tone).toBe("danger");
    expect(summary?.prs.map((p) => p.number)).toEqual([1, 2, 3]);
  });
});

describe("repoSlugFromPrUrl", () => {
  it("extracts owner/repo from a GitHub PR URL", () => {
    expect(repoSlugFromPrUrl("https://github.com/bharathvbcr/GitPulse/pull/123")).toBe(
      "bharathvbcr/GitPulse",
    );
    expect(repoSlugFromPrUrl("not-a-url")).toBe("");
  });
});
