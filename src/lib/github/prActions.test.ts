// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  checkoutPullRequestInPlace,
  describePrAction,
  elsewhereNotice,
  describePrWorktree,
  mapReviewCommentSide,
  mapReviewCommentsToGitHub,
  openPullRequestWorktree,
  prActionFailure,
  pullRequestEdit,
  setPullRequestFileViewed,
  withVerdict,
  type PrWorktreeOpened,
} from "./prActions";
import type { PullRequestDetail } from "./types";
import type { ReviewComment } from "../diff/reviewComments";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", async (actual) => ({
  ...(await actual<typeof import("../ipc/invoke")>()),
  invoke: (...args: unknown[]) => invoke(...args),
}));

const pr: PullRequestDetail = {
  number: 7,
  title: "Add search",
  state: "OPEN",
  url: "https://github.com/acme/gitpulse/pull/7",
  is_draft: false,
  author: "ada",
  head_ref: "feat/search",
  base_ref: "main",
  head_oid: "c".repeat(40),
  repository: "acme/gitpulse",
  body: "",
  body_truncated: false,
  additions: 1,
  deletions: 0,
  changed_files: 1,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "success",
  checks: [],
};

describe("describePrAction", () => {
  it("says every action is published, and where", () => {
    for (const action of [
      { kind: "create", title: "t", body: "", base: "main", draft: false } as const,
      { kind: "review", number: 7, verdict: "approve", body: "" } as const,
      { kind: "merge", number: 7, method: "squash", delete_branch: false, head_oid: pr.head_oid } as const,
      { kind: "comment", number: 7, body: "Looks good!" } as const,
      {
        kind: "toggle_checklist_item",
        number: 7,
        item_index: 0,
        expected_checked: false,
        expected_body: "- [ ] Verify build",
        item_label: "Verify build",
      } as const,
    ]) {
      expect(describePrAction(action, "acme/gitpulse", { pr, headBranch: "feat/x" }).message).toContain(
        "published on GitHub (acme/gitpulse)",
      );
    }
  });

  it("names the pinned head and the branch deletion on a merge, and marks it destructive", () => {
    const confirmation = describePrAction(
      { kind: "merge", number: 7, method: "squash", delete_branch: true, head_oid: pr.head_oid },
      "acme/gitpulse",
      { pr },
    );
    expect(confirmation.destructive).toBe(true);
    expect(confirmation.message).toContain("Merge #7 Add search from feat/search into main as one squashed commit?");
    expect(confirmation.message).toContain("Only if its head is still ccccccc");
    expect(confirmation.message).toContain("deleted on GitHub and locally");
    expect(confirmation.message).toContain("cannot be undone");
  });

  it("names a fork's branch with its owner, and does not promise to delete it", () => {
    const fork = { ...pr, head_ref: "main", is_cross_repository: true, head_owner: "contributor" };
    const merge = { kind: "merge", number: 7, method: "squash", delete_branch: true, head_oid: pr.head_oid } as const;
    const message = describePrAction(merge, "acme/gitpulse", { pr: fork }).message;
    expect(message).toContain("from contributor:main into main as one squashed commit?");
    expect(message).toContain("The branch contributor:main is in a fork, so it is not deleted.");
    expect(message).not.toContain("deleted on GitHub and locally");
    expect(describePrAction({ kind: "close", number: 7 }, "acme/gitpulse", { pr: fork }).message).toContain("contributor:main is kept");
  });

  it("states that creating never pushes, and quotes a review's text", () => {
    const create = describePrAction(
      { kind: "create", title: " Add search ", body: "", base: "main", draft: true },
      "acme/gitpulse",
      { headBranch: "feat/search" },
    );
    expect(create.message).toContain("Open a draft pull request from feat/search into main?");
    expect(create.message).toContain("Waylode does not push");
    const published = describePrAction(
      { kind: "create", title: "Add search", body: "", base: "main", draft: false },
      "acme/gitpulse",
      {
        headBranch: "feat/search",
        publish: { to: { remote: "company", url: "git@github.com:acme/app.git" }, push: async () => true },
      },
    );
    expect(published.message).toContain(
      "feat/search does not track an existing remote branch, so Waylode first pushes it to company (git@github.com:acme/app.git).",
    );
    expect(published.message).not.toContain("does not push");
    expect(published.confirmLabel).toBe("Push and Open Pull Request");
    const explicitHead = describePrAction(
      { kind: "create", title: "Part 2", body: "", base: "feat/b1", head: "feat/b2", draft: false },
      "acme/gitpulse",
      { headBranch: "main" },
    );
    expect(explicitHead.message).toContain("Open a pull request from feat/b2 into feat/b1?");
    const review = describePrAction(
      { kind: "review", number: 7, verdict: "request_changes", body: "Please add tests" },
      "acme/gitpulse",
      { pr },
    );
    expect(review.message).toContain("Request changes on #7 Add search?");
    expect(review.message).toContain("Please add tests");
    expect(review.destructive).toBe(false);
  });

  it("discloses the head branch, the push, reviewers, labels, and assignees", () => {
    const confirmation = describePrAction(
      {
        kind: "create",
        title: "Add PR composer",
        body: "Summary",
        base: "main",
        head: "feat/pr-composer",
        reviewers: ["alice"],
        labels: ["enhancement"],
        assignees: ["bharath"],
        draft: false,
      },
      "acme/gitpulse",
      {
        headBranch: "feat/pr-composer",
        publish: { to: { remote: "fork", url: "https://github.com/me/app.git" }, push: async () => true },
      },
    );
    expect(confirmation.message).toContain("Open a pull request from feat/pr-composer into main?");
    expect(confirmation.message).toContain("so Waylode first pushes it to fork (https://github.com/me/app.git).");
    // The push goes where the branch is configured to, which need not be origin.
    expect(confirmation.message).not.toContain("origin");
    expect(confirmation.message).toContain("Reviewers: alice");
    expect(confirmation.message).toContain("Labels: enhancement");
    expect(confirmation.message).toContain("Assignees: bharath");
    expect(confirmation.confirmLabel).toBe("Push and Open Pull Request");
  });

  it("includes inline comment count, repo slug, and pinned short SHA in review confirmation", () => {
    const confirmation = describePrAction(
      {
        kind: "review",
        number: 7,
        verdict: "request_changes",
        body: "",
        commit_id: "6b162b8ea8901228e2e6eca384eed34c40fbf3a7",
        comments: [
          { path: "src/auth.ts", line: 11, side: "right", body: "Use typed DomainError" },
          { path: "src/auth.ts", line: 18, side: "right", body: "Guard empty payload" },
        ],
      },
      "acme/gitpulse",
      { pr },
    );
    expect(confirmation.title).toBe("Submit Review");
    expect(confirmation.message).toContain("Includes 2 inline comments pinned to 6b162b8.");
    expect(confirmation.message).toContain("No summary text.");
    expect(confirmation.message).toContain("published on GitHub (acme/gitpulse)");
    expect(confirmation.destructive).toBe(false);

    const single = describePrAction(
      {
        kind: "review",
        number: 7,
        verdict: "comment",
        body: "Looks close",
        commit_id: pr.head_oid,
        comments: [{ path: "src/auth.ts", line: 9, side: "left", body: "Why removed?" }],
      },
      "acme/gitpulse",
      { pr },
    );
    expect(single.message).toContain("Includes 1 inline comment pinned to ccccccc.");
    expect(single.message).toContain("Review text:\nLooks close");
  });

  it("quotes a thread reply, and names whether a thread is resolved or reopened", () => {
    const reply = describePrAction(
      { kind: "reply_thread", number: 7, thread_id: "PRRT_1", body: " Fixed in the last commit. " },
      "acme/gitpulse",
      { pr },
    );
    expect(reply.title).toBe("Reply to Review Thread");
    expect(reply.message).toContain("in a review thread on #7 Add search?");
    expect(reply.message).toContain("Reply text:\nFixed in the last commit.\n");
    expect(reply.message).toContain("published on GitHub (acme/gitpulse)");

    for (const [resolved, verb] of [[true, "Resolve"], [false, "Unresolve"]] as const) {
      const confirmation = describePrAction(
        { kind: "resolve_thread", number: 7, thread_id: "PRRT_1", resolved },
        "acme/gitpulse",
        { pr },
      );
      expect(confirmation.confirmLabel).toBe(verb);
      expect(confirmation.message).toContain(`${verb} this review thread on #7 Add search?`);
      expect(confirmation.message).toContain("published on GitHub (acme/gitpulse)");
    }
  });

  it("quotes standalone comments and names checklist toggles with conflict protection", () => {
    const comment = describePrAction(
      { kind: "comment", number: 7, body: "Ready once CI passes" },
      "acme/gitpulse",
      { pr },
    );
    expect(comment.title).toBe("Post Pull Request Comment");
    expect(comment.confirmLabel).toBe("Post Comment");
    expect(comment.message).toContain("Post a comment on #7 Add search?");
    expect(comment.message).toContain("Ready once CI passes");
    expect(comment.destructive).toBe(false);

    const toggle = describePrAction(
      {
        kind: "toggle_checklist_item",
        number: 7,
        item_index: 1,
        expected_checked: false,
        expected_body: "- [ ] A\n- [ ] Verify tests",
        item_label: "Verify tests",
      },
      "acme/gitpulse",
      { pr },
    );
    expect(toggle.title).toBe("Update Pull Request Checklist");
    expect(toggle.confirmLabel).toBe("Check Off Item");
    expect(toggle.message).toContain('Check off "Verify tests" in #7 Add search?');
    expect(toggle.message).toContain("refuses to save if it changed on GitHub");
    expect(toggle.destructive).toBe(false);
  });
});

describe("a pull request's lifecycle actions", () => {
  const ask = (action: Parameters<typeof describePrAction>[0]) =>
    describePrAction(action, "acme/gitpulse", { pr });

  it("asks before each, naming the pull request and where it is published", () => {
    for (const [action, says] of [
      [{ kind: "ready", number: 7 }, "Mark #7 Add search ready for review?"],
      [{ kind: "ready", number: 7, undo: true }, "Convert #7 Add search back to a draft?"],
      [{ kind: "reopen", number: 7 }, "Reopen #7 Add search?"],
      [{ kind: "update_branch", number: 7 }, "Merge main into feat/search on GitHub?"],
      [{ kind: "edit", number: 7, base: "develop" }, "Base branch: main → develop"],
      [{ kind: "disable_auto_merge", number: 7 }, "Disable auto-merge on #7 Add search?"],
    ] as const) {
      const confirmation = ask(action);
      expect(confirmation.message).toContain(says);
      expect(confirmation.message).toContain("published on GitHub (acme/gitpulse)");
      expect(confirmation.destructive).toBe(false);
    }
  });

  it("asks for auto-merge as it asks for a merge, and promises no branch deletion", () => {
    const { message, destructive } = ask({ kind: "enable_auto_merge", number: 7, method: "squash", head_oid: "a".repeat(40) });
    expect(destructive).toBe(true);
    expect(message).toContain("Enable auto-merge on #7 Add search");
    expect(message).toContain("as one squashed commit?");
    expect(message).toContain("it may merge right away");
    expect(message).toContain("aaaaaaa");
    expect(message).toContain("Waylode does not delete the branch.");
    expect(message).toContain("published on GitHub (acme/gitpulse)");
    expect(message).toContain("A merge cannot be undone from here.");
  });

  it("marks closing and rebasing destructive, and says that closing keeps the branch", () => {
    const close = ask({ kind: "close", number: 7 });
    expect(close.destructive).toBe(true);
    expect(close.message).toContain("Close #7 Add search without merging it?");
    expect(close.message).toContain("The branch feat/search is kept");
    const rebase = ask({ kind: "update_branch", number: 7, rebase: true });
    expect(rebase.destructive).toBe(true);
    expect(rebase.message).toContain("rewrites the commits of feat/search");
  });

  it("sends only what an edit changed, and the description it was edited from", () => {
    const before = { ...pr, body: "One\r\nTwo" };
    const form = { title: pr.title, base: pr.base_ref, body: "One\nTwo" };
    expect(pullRequestEdit(before, form)).toBeNull();
    expect(pullRequestEdit(before, { ...form, title: " " })).toBeNull();
    expect(pullRequestEdit(before, { ...form, base: "" })).toBeNull();
    expect(pullRequestEdit(before, { ...form, title: "Search " })).toEqual({ kind: "edit", number: 7, title: "Search" });
    expect(pullRequestEdit(before, { ...form, body: "Three" })).toEqual({
      kind: "edit",
      number: 7,
      body: "Three",
      expected_body: "One\r\nTwo",
    });
    expect(pullRequestEdit(before, { ...form, body: "One\nThree" })?.body).toBe("One\r\nThree");
    // A description cut for display would lose its end.
    expect(pullRequestEdit({ ...before, body_truncated: true }, { ...form, body: "Three" })).toBeNull();
  });

  it("names what did not go through", () => {
    expect(prActionFailure({ kind: "close", number: 7 })).toEqual({ verb: "close", object: "#7" });
    expect(prActionFailure({ kind: "ready", number: 7 })).toEqual({ verb: "mark", object: "#7 ready for review" });
    expect(prActionFailure({ kind: "update_branch", number: 7 })).toEqual({ verb: "update", object: "the branch of #7" });
    expect(prActionFailure({ kind: "enable_auto_merge", number: 7, method: "merge", head_oid: "" })).toEqual({
      verb: "enable auto-merge on",
      object: "#7",
    });
    expect(prActionFailure({ kind: "disable_auto_merge", number: 7 })).toEqual({
      verb: "disable auto-merge on",
      object: "#7",
    });
  });
});

describe("an approval's confirmation", () => {
  it("names the commit it approves", () => {
    const { message } = describePrAction(
      { kind: "review", number: 7, verdict: "approve", body: "", commit_id: "d".repeat(40) },
      "acme/gitpulse",
      { pr },
    );
    expect(message).toContain("Approves commit ddddddd. If the head has moved past it, nothing is approved.");
  });
});

describe("a write that goes somewhere other than origin", () => {
  it("is said, naming the repository, and only then", () => {
    expect(elsewhereNotice({ repository: "acme/app", apart_from_origin: true })).toBe("This goes to acme/app, not to origin.");
    expect(elsewhereNotice({ repository: "me/app", apart_from_origin: false })).toBe("");
    expect(elsewhereNotice(null)).toBe("");
  });
});

describe("setPullRequestFileViewed", () => {
  it("goes through the gated pull-request action", async () => {
    invoke.mockReset();
    invoke.mockResolvedValue({ policy: null, output: "" });
    await setPullRequestFileViewed("/repo", "acme/gitpulse", 7, "PR_1", "src/a.ts", true);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("cmd_github_pr_action", {
      repoPath: "/repo",
      repository: "acme/gitpulse",
      action: { kind: "set_file_viewed", number: 7, pull_request_id: "PR_1", path: "src/a.ts", viewed: true },
    });
    invoke.mockRejectedValue(new Error("refused by policy"));
    await expect(setPullRequestFileViewed("/repo", "acme/gitpulse", 7, "PR_1", "src/a.ts", false)).rejects.toThrow("refused by policy");
  });
});

describe("mapReviewCommentsToGitHub", () => {
  it("maps old to left, new and ctx to right, and expands multi-line ranges", () => {
    expect(mapReviewCommentSide("old")).toBe("left");
    expect(mapReviewCommentSide("new")).toBe("right");
    expect(mapReviewCommentSide("ctx")).toBe("right");

    const comments: ReviewComment[] = [
      {
        id: "1",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 9,
        endLine: 9,
        side: "old",
        snippet: "- old line",
        note: "Why remove this check?",
        createdAt: 1,
      },
      {
        id: "2",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 11,
        endLine: 11,
        side: "new",
        snippet: "+ new line",
        note: "Use typed error",
        createdAt: 2,
      },
      {
        id: "3",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 14,
        endLine: 16,
        side: "ctx",
        snippet: " context",
        note: "Extract helper for this range",
        createdAt: 3,
      },
    ];

    expect(mapReviewCommentsToGitHub(comments)).toEqual([
      {
        path: "src/auth.ts",
        line: 9,
        side: "left",
        body: "Why remove this check?",
      },
      {
        path: "src/auth.ts",
        line: 11,
        side: "right",
        body: "Use typed error",
      },
      {
        path: "src/auth.ts",
        start_line: 14,
        start_side: "right",
        line: 16,
        side: "right",
        body: "Extract helper for this range",
      },
    ]);
  });
});

const opened: PrWorktreeOpened = {
  path: "/work/gitpulse.pr-7",
  branch: "pr/7",
  reused: false,
  head_oid: "a".repeat(40),
  cross_repository: false,
  head_ref: "feature",
  head_owner: "acme",
  created: {
    path: "/work/gitpulse.pr-7",
    cache_error: null,
    hook_error: null,
  },
  update_error: null,
};

describe("describePrWorktree", () => {
  it("says where the worktree is and nothing else when every step happened", () => {
    expect(describePrWorktree(opened)).toBe("Opened worktree pr/7 at /work/gitpulse.pr-7");
    expect(describePrWorktree({ ...opened, reused: true, created: null })).toBe(
      "Reused worktree pr/7 at /work/gitpulse.pr-7",
    );
  });

  it("says a branch that could not be updated is not the pull request head", () => {
    const text = describePrWorktree({
      ...opened,
      reused: true,
      created: null,
      update_error: "The local branch cannot fast-forward",
    });
    expect(text).toContain("pr/7 was not brought up to the pull request head");
    expect(text).toContain("cannot fast-forward");
  });

  it("surfaces cache, hook, disk and DevMap outcomes of a created worktree", () => {
    const text = describePrWorktree({
      ...opened,
      created: {
        path: opened.path,
        cache_error: "node_modules: permission denied",
        hook_error: "exit 1",
        low_disk: { cause: "below_floor", free_bytes: 1, floor_bytes: 2, cap_bytes: null, skipped: ["target"] },
        disk_unknown: true,
        devmap: { status: "failed", error: "no store" },
      },
    });
    expect(text).toContain("build caches were not copied: node_modules: permission denied");
    expect(text).toContain("post-create hook did not finish");
    expect(text).toContain("for want of disk: target");
    expect(text).toContain("Free disk space couldn't be read");
    expect(text).toContain("Code map setup failed: no store");
  });
});

describe("opening a pull request", () => {
  beforeEach(() => {
    invoke.mockReset();
  });

  it("opens in a new worktree through its own command, never the in-place checkout", async () => {
    invoke.mockResolvedValue({ policy: null, output: opened });
    const result = await openPullRequestWorktree("/repo", "acme/app", 7);
    expect(result.output).toEqual(opened);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_github_open_pr_worktree", {
      repoPath: "/repo",
      number: 7,
      cowCaches: true,
      runHooks: false,
      repository: "acme/app",
    });
  });

  it("keeps in-place checkout as a separate command", async () => {
    invoke.mockResolvedValue({ policy: null, output: "Switched" });
    await checkoutPullRequestInPlace("/repo", "acme/app", 7);
    expect(invoke).toHaveBeenCalledWith("cmd_github_checkout_pr", { repoPath: "/repo", number: 7, repository: "acme/app" });
  });

  it("rejects with the backend's refusal and records nothing", async () => {
    invoke.mockRejectedValue(new Error("Worktree path already exists: /x"));
    await expect(openPullRequestWorktree("/repo", "acme/app", 7)).rejects.toThrow("already exists");
  });
});

describe("withVerdict", () => {
  it("appends the gate's verdict only when there is one", () => {
    expect(withVerdict("Checked out", null)).toBe("Checked out");
    expect(withVerdict("Checked out", undefined)).toBe("Checked out");
    expect(withVerdict("Checked out", { status: "allowed" } as never)).toBe("Checked out — Policy: clean");
  });
});
