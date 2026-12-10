import { describe, expect, it } from "vitest";
import type { PullRequestDetail, PullRequestInfo } from "../github/types";
import type { ForgeRepoRef } from "./client";
import {
  describeForgeMergeConfirmation,
  describeForgeReviewConfirmation,
  filterForgePullRequests,
  forgeTargetMatchesLocalRepo,
  formatForgePrNumber,
} from "./drawerState";

const gitlabRepo: ForgeRepoRef = {
  kind: "git_lab",
  host: "gitlab.com",
  owner: "acme/core",
  name: "service",
  full_path: "acme/core/service",
};

const bitbucketRepo: ForgeRepoRef = {
  kind: "bitbucket",
  host: "bitbucket.org",
  owner: "acme",
  name: "web",
  full_path: "acme/web",
};

const samplePrs: PullRequestInfo[] = [
  {
    number: 42,
    title: "feat: split-pane forge review drawer",
    state: "OPEN",
    head_ref: "feat/review-drawer",
    base_ref: "main",
    url: "https://gitlab.com/acme/core/service/-/merge_requests/42",
    is_draft: false,
    ci_status: "success",
    created_at: "2026-03-01T10:00:00Z",
    updated_at: "2026-03-01T11:00:00Z",
    review_decision: "",
    first_review_at: "",
    head_owner: "ada",
  },
  {
    number: 99,
    title: "fix: Bitbucket diffstat pagination",
    state: "OPEN",
    head_ref: "fix/diffstat",
    base_ref: "develop",
    url: "https://gitlab.com/acme/core/service/-/merge_requests/99",
    is_draft: true,
    ci_status: "running",
    created_at: "2026-03-02T10:00:00Z",
    updated_at: "2026-03-02T11:00:00Z",
    review_decision: "",
    first_review_at: "",
    head_owner: "grace",
  },
];

const sampleDetail: PullRequestDetail = {
  number: 42,
  title: "feat: split-pane forge review drawer",
  state: "OPEN",
  url: "https://gitlab.com/acme/core/service/-/merge_requests/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/review-drawer",
  base_ref: "main",
  head_oid: "abcdef1234567890",
  body: "Implements the drawer.",
  body_truncated: false,
  additions: 120,
  deletions: 15,
  changed_files: 4,
  mergeable: "MERGEABLE",
  merge_state: "mergeable",
  review_decision: "APPROVED",
  ci_status: "success",
};

describe("forge/drawerState", () => {
  it("formats GitLab MR numbers with ! and Bitbucket PR numbers with #", () => {
    expect(formatForgePrNumber("git_lab", 42)).toBe("!42");
    expect(formatForgePrNumber("bitbucket", 12)).toBe("#12");
  });

  it("matches local repo only when repo path, host, kind, and full_path match", () => {
    expect(
      forgeTargetMatchesLocalRepo("/workspace/service", gitlabRepo, {
        ...gitlabRepo,
        host: "GitLab.com",
        full_path: "Acme/Core/Service",
      }),
    ).toBe(true);

    // Manual override to a secondary repository disables local checkout
    expect(
      forgeTargetMatchesLocalRepo("/workspace/service", gitlabRepo, {
        ...gitlabRepo,
        name: "other",
        full_path: "acme/core/other",
      }),
    ).toBe(false);

    // Missing local repo path disables local checkout
    expect(forgeTargetMatchesLocalRepo(null, gitlabRepo, gitlabRepo)).toBe(false);
    expect(forgeTargetMatchesLocalRepo("", gitlabRepo, gitlabRepo)).toBe(false);
  });

  it("filters MRs/PRs by number, title, branch, and author", () => {
    expect(filterForgePullRequests(samplePrs, "")).toHaveLength(2);
    expect(filterForgePullRequests(samplePrs, "!42").map((p) => p.number)).toEqual([42]);
    expect(filterForgePullRequests(samplePrs, "#99").map((p) => p.number)).toEqual([99]);
    expect(filterForgePullRequests(samplePrs, "diffstat").map((p) => p.number)).toEqual([99]);
    expect(filterForgePullRequests(samplePrs, "ada").map((p) => p.number)).toEqual([42]);
    expect(filterForgePullRequests(samplePrs, "develop").map((p) => p.number)).toEqual([99]);
  });

  it("builds review and SHA-pinned merge confirmation dialogs for GitLab and Bitbucket", () => {
    const reviewConfirm = describeForgeReviewConfirmation(
      gitlabRepo,
      42,
      "approve",
      "Ship it!",
      sampleDetail,
    );
    expect(reviewConfirm.title).toBe("Approve Merge Request");
    expect(reviewConfirm.destructive).toBe(false);
    expect(reviewConfirm.message).toContain("!42");
    expect(reviewConfirm.message).toContain("Ship it!");
    expect(reviewConfirm.message).toContain("GitLab");

    const mergeConfirm = describeForgeMergeConfirmation(
      bitbucketRepo,
      { ...sampleDetail, number: 12 },
      "squash",
      true,
    );
    expect(mergeConfirm.title).toBe("Merge Pull Request");
    expect(mergeConfirm.destructive).toBe(true);
    expect(mergeConfirm.message).toContain("#12");
    expect(mergeConfirm.message).toContain("abcdef1");
    expect(mergeConfirm.message).toContain("deleted on Bitbucket");
  });
});
