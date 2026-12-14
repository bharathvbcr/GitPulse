import { describe, expect, it } from "vitest";
import type { PullRequestInfo } from "./types";
import type { PullRequestRead } from "./pullRequestReads";
import {
  describePullRequestBadge,
  indexPullRequestsByBranch,
  isOpenLocalPullRequest,
  isOpenPullRequest,
  summarizeRepoPullRequests,
} from "./prLookup";

const NOW = 1_800_000_000_000;
const MIN = 60_000;

function pr(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 42,
    title: "Add shared PR index",
    state: "OPEN",
    head_ref: "feat/pr-index",
    base_ref: "main",
    url: "https://example.test/pr/42",
    is_draft: false,
    ci_status: "success",
    created_at: "",
    updated_at: "",
    review_decision: "APPROVED",
    first_review_at: "",
    ...overrides,
  };
}

function read(prs: readonly PullRequestInfo[], at = NOW - 5 * MIN): PullRequestRead {
  return { prs, at };
}

describe("isOpenPullRequest & isOpenLocalPullRequest", () => {
  it("accepts open PRs and rejects closed or merged PRs", () => {
    expect(isOpenPullRequest(pr({ state: "OPEN" }))).toBe(true);
    expect(isOpenPullRequest(pr({ state: "open" }))).toBe(true);
    expect(isOpenPullRequest(pr({ state: "CLOSED" }))).toBe(false);
    expect(isOpenPullRequest(pr({ state: "merged" }))).toBe(false);
  });

  it("rejects cross-repository fork PRs for local branch matching", () => {
    expect(isOpenLocalPullRequest(pr({ is_cross_repository: false }))).toBe(true);
    expect(isOpenLocalPullRequest(pr({ is_cross_repository: undefined }))).toBe(true);
    expect(isOpenLocalPullRequest(pr({ is_cross_repository: true }))).toBe(false);
  });
});

describe("indexPullRequestsByBranch", () => {
  it("returns an empty map when no cached read exists", () => {
    expect(indexPullRequestsByBranch(undefined).size).toBe(0);
  });

  it("indexes open non-fork PRs by head_ref and keeps the first match per branch", () => {
    const map = indexPullRequestsByBranch(
      read([
        pr({ number: 1, head_ref: "feat/a" }),
        pr({ number: 2, head_ref: "feat/a" }),
        pr({ number: 3, head_ref: "feat/fork", is_cross_repository: true }),
        pr({ number: 4, head_ref: "feat/closed", state: "CLOSED" }),
        pr({ number: 5, head_ref: "feat/merged", state: "MERGED" }),
        pr({ number: 6, head_ref: "feat/b" }),
      ]),
    );
    expect(map.get("feat/a")?.number).toBe(1);
    expect(map.get("feat/b")?.number).toBe(6);
    expect(map.has("feat/fork")).toBe(false);
    expect(map.has("feat/closed")).toBe(false);
    expect(map.has("feat/merged")).toBe(false);
  });
});

describe("summarizeRepoPullRequests", () => {
  it("returns null when the repository has never been read", () => {
    expect(summarizeRepoPullRequests(undefined)).toBeNull();
  });

  it("summarizes open, failing CI, changes requested, and approved counts with readAt", () => {
    const at = NOW - 10 * MIN;
    const summary = summarizeRepoPullRequests(
      read(
        [
          pr({ number: 1, ci_status: "failure", review_decision: "CHANGES_REQUESTED" }),
          pr({ number: 2, ci_status: "success", review_decision: "APPROVED" }),
          pr({ number: 3, ci_status: "FAILURE", review_decision: "APPROVED", is_cross_repository: true }),
          pr({ number: 4, state: "MERGED", ci_status: "failure", review_decision: "CHANGES_REQUESTED" }),
        ],
        at,
      ),
    );
    expect(summary).toEqual({
      open: 3,
      failingCi: 2,
      changesRequested: 1,
      approved: 2,
      readAt: at,
    });
  });

  it("returns an explicit zero summary when a cached read returned zero open PRs", () => {
    const at = NOW - MIN;
    expect(summarizeRepoPullRequests(read([], at))).toEqual({
      open: 0,
      failingCi: 0,
      changesRequested: 0,
      approved: 0,
      readAt: at,
    });
  });
});

describe("describePullRequestBadge", () => {
  it("includes draft state, CI tone, review decision, read age, and title", () => {
    const badge = describePullRequestBadge(
      pr({
        number: 17,
        title: "Fix sidebar",
        is_draft: true,
        ci_status: "failure",
        review_decision: "CHANGES_REQUESTED",
      }),
      NOW - 5 * MIN,
      NOW,
    );
    expect(badge).toEqual({
      number: 17,
      text: "#17",
      tone: "danger",
      label: "Draft pull request #17, checks failing, changes requested, as of 5m ago: Fix sidebar",
    });
  });

  it("handles unknown CI and missing review decision without fabricating status", () => {
    const badge = describePullRequestBadge(
      pr({ ci_status: "", review_decision: "" }),
      NOW,
      NOW,
    );
    expect(badge.tone).toBe("neutral");
    expect(badge.label).toContain("checks unknown");
    expect(badge.label).toContain("review not reported");
  });
});
