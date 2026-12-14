import { describe, expect, it } from "vitest";
import type { PullRequestInfo } from "./types";
import {
  isLocalOpenPullRequest,
  openPullRequestsByBranch,
  prBadgeLabel,
  prBadgeTone,
  prBadgeTooltip,
  pullRequestForBranch,
} from "./prLookup";

function pr(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 42,
    title: "Add persisted PR snapshots",
    state: "OPEN",
    head_ref: "feat/pr-snapshots",
    base_ref: "main",
    url: "https://github.com/org/repo/pull/42",
    is_draft: false,
    ci_status: "success",
    created_at: "",
    updated_at: "2026-12-13T10:00:00Z",
    review_decision: "",
    first_review_at: "",
    is_cross_repository: false,
    head_owner: "org",
    ...overrides,
  };
}

describe("prLookup", () => {
  it("maps open non-fork PRs by head_ref and ignores closed, merged, and fork PRs", () => {
    const local = pr({ number: 10, head_ref: "feat/a" });
    const fork = pr({ number: 11, head_ref: "main", is_cross_repository: true });
    const closed = pr({ number: 12, head_ref: "feat/closed", state: "CLOSED" });
    const merged = pr({ number: 13, head_ref: "feat/merged", state: "MERGED" });

    expect(isLocalOpenPullRequest(local)).toBe(true);
    expect(isLocalOpenPullRequest(fork)).toBe(false);
    expect(isLocalOpenPullRequest(closed)).toBe(false);
    expect(isLocalOpenPullRequest(merged)).toBe(false);

    const map = openPullRequestsByBranch([local, fork, closed, merged]);
    expect(map.size).toBe(1);
    expect(map.get("feat/a")?.number).toBe(10);
    expect(map.has("main")).toBe(false);

    const read = { prs: [local, fork], at: 1_000 };
    expect(pullRequestForBranch(read, "feat/a")?.number).toBe(10);
    expect(pullRequestForBranch(read, "main")).toBeNull();
    expect(pullRequestForBranch(undefined, "feat/a")).toBeNull();
  });

  it("derives badge tone prioritizing failing CI, then changes requested / pending, then success", () => {
    expect(prBadgeTone(pr({ ci_status: "failure", review_decision: "APPROVED" }))).toBe("danger");
    expect(prBadgeTone(pr({ ci_status: "success", review_decision: "CHANGES_REQUESTED" }))).toBe("warn");
    expect(prBadgeTone(pr({ ci_status: "pending" }))).toBe("warn");
    expect(prBadgeTone(pr({ ci_status: "success" }))).toBe("ok");
    expect(prBadgeTone(pr({ ci_status: "none" }))).toBe("neutral");
  });

  it("formats compact label and dated tooltip carrying the snapshot age", () => {
    const readAt = Date.parse("2026-12-13T10:00:00Z");
    const now = Date.parse("2026-12-13T13:00:00Z");
    const target = pr({
      number: 77,
      title: "Fix flaky check",
      ci_status: "failure",
      review_decision: "CHANGES_REQUESTED",
      is_draft: true,
    });
    expect(prBadgeLabel(target)).toBe("#77");
    const tip = prBadgeTooltip(target, readAt, now);
    expect(tip).toContain("Draft PR #77");
    expect(tip).toContain("checks failing");
    expect(tip).toContain("changes requested");
    expect(tip).toContain("as of 3h ago");
    expect(tip).toContain("Fix flaky check");
  });
});
