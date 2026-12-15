import { describe, expect, it } from "vitest";
import {
  buildInboxRepoGroups,
  filterInboxPullRequests,
  inboxQueueCounts,
  prInInboxQueue,
} from "./inboxModel";
import { describePrAction } from "./prActions";
import type { InboxPullRequest, PersistedStackLink } from "./types";

function makePr(overrides: Partial<InboxPullRequest> = {}): InboxPullRequest {
  return {
    repo_path: "/repos/waylode-core",
    repo_slug: "org/waylode-core",
    number: 1,
    title: "feat: sample",
    state: "OPEN",
    author: "elena",
    requested_reviewers: ["me"],
    assignees: [],
    mentions_me: false,
    base_ref: "main",
    head_ref: "feat/sample",
    head_oid: "1111111111111111111111111111111111111111",
    url: "https://github.com/org/waylode-core/pull/1",
    is_draft: false,
    review_decision: "REVIEW_REQUIRED",
    ci_status: "success",
    additions: 10,
    deletions: 2,
    changed_files: 1,
    created_at: "2026-12-14T10:00:00Z",
    updated_at: "2026-12-15T10:00:00Z",
    synced_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

describe("inboxModel", () => {
  it("classifies PRs across Needs my review, Authored, Assigned, Mentions, and Drafts", () => {
    const prs: InboxPullRequest[] = [
      makePr({ number: 10, requested_reviewers: ["me"], author: "elena" }),
      makePr({ number: 11, requested_reviewers: [], author: "me", assignees: ["me"] }),
      makePr({ number: 12, requested_reviewers: [], author: "kenji", mentions_me: true }),
      makePr({ number: 13, requested_reviewers: ["me"], author: "me", is_draft: true }),
      makePr({ number: 14, state: "MERGED", requested_reviewers: ["me"] }),
    ];

    expect(prInInboxQueue(prs[0], "review", "me")).toBe(true);
    expect(prInInboxQueue(prs[3], "review", "me")).toBe(false);
    expect(prInInboxQueue(prs[3], "drafts", "me")).toBe(true);
    expect(prInInboxQueue(prs[4], "review", "me")).toBe(false);

    const counts = inboxQueueCounts(prs, "me");
    expect(counts).toEqual({
      review: 1,
      authored: 2,
      assigned: 1,
      mentions: 1,
      drafts: 1,
    });

    const searched = filterInboxPullRequests(prs, "review", "me", "#10");
    expect(searched.map((p) => p.number)).toEqual([10]);
  });

  it("reconstructs stack chains across squashed parent merges using persisted SQLite links", () => {
    const parent = makePr({
      number: 412,
      title: "feat(auth): core token store",
      state: "MERGED",
      head_ref: "feat/auth-core",
      base_ref: "main",
      requested_reviewers: [],
    });
    const child1 = makePr({
      number: 413,
      title: "feat(auth): background refresh scheduler",
      head_ref: "feat/auth-refresh",
      base_ref: "feat/auth-core",
    });
    const child2 = makePr({
      number: 414,
      title: "feat(auth): session revocation webhook",
      head_ref: "feat/auth-webhook",
      base_ref: "feat/auth-refresh",
    });
    const otherRepo = makePr({
      repo_path: "/repos/manvi-agent",
      repo_slug: "org/manvi-agent",
      number: 189,
      title: "perf(runner): stream AST diff chunks",
      head_ref: "perf/ast-stream",
      base_ref: "main",
    });

    const links: PersistedStackLink[] = [
      {
        repo_path: "/repos/waylode-core",
        branch: "feat/auth-refresh",
        parent_branch: "feat/auth-core",
        base_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        pr_number: 413,
        updated_at_ms: 1_700_000_000_000,
      },
      {
        repo_path: "/repos/waylode-core",
        branch: "feat/auth-webhook",
        parent_branch: "feat/auth-refresh",
        base_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        pr_number: 414,
        updated_at_ms: 1_700_000_000_000,
      },
    ];

    const allPrs = [parent, child1, child2, otherRepo];
    const visible = filterInboxPullRequests(allPrs, "review", "me", "");
    const groups = buildInboxRepoGroups(visible, allPrs, links);

    expect(groups.map((g) => g.repoSlug)).toEqual(["org/waylode-core", "org/manvi-agent"]);
    const coreRows = groups[0].rows;
    expect(coreRows.map((r) => r.pr.number)).toEqual([412, 413, 414]);
    expect(coreRows[0].isMergedParent).toBe(true);
    expect(coreRows[0].stackIndex).toBe(1);
    expect(coreRows[0].stackTotal).toBe(3);
    expect(coreRows[1].parentSquashed).toBe(true);
    expect(coreRows[1].mergedParentPr).toBe(412);
    expect(coreRows[1].affectedChildCount).toBe(2);
    expect(coreRows[2].parentSquashed).toBe(true);
  });

  it("describes edit_base and edit_body PR actions for explicit user confirmation", () => {
    const baseConfirm = describePrAction(
      { kind: "edit_base", number: 413, base: "main" },
      "org/waylode-core",
      {},
    );
    expect(baseConfirm.title).toContain("Retarget");
    expect(baseConfirm.message).toContain("#413");
    expect(baseConfirm.message).toContain("main");

    const bodyConfirm = describePrAction(
      { kind: "edit_body", number: 413, body: "Updated body" },
      "org/waylode-core",
      {},
    );
    expect(bodyConfirm.title).toContain("Description");
    expect(bodyConfirm.message).toContain("#413");
  });
});
