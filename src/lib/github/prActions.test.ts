import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  checkoutPullRequestInPlace,
  describePrAction,
  describePrWorktree,
  openPullRequestWorktree,
  reviewCommentsToInlinePayload,
  runPrThreadAction,
  type PrWorktreeOpened,
} from "./prActions";
import type { PullRequestDetail } from "./types";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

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
  body: "",
  body_truncated: false,
  additions: 1,
  deletions: 0,
  changed_files: 1,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "success",
  commits: [],
  checks: [],
  checks_truncated: false,
  comments: [],
  comments_truncated: false,
  reviews: [],
  reviews_truncated: false,
};

describe("describePrAction", () => {
  it("says every action is published, and where", () => {
    for (const action of [
      { kind: "create", title: "t", body: "", base: "main", draft: false } as const,
      { kind: "review", number: 7, verdict: "approve", body: "" } as const,
      { kind: "merge", number: 7, method: "squash", delete_branch: false, head_oid: pr.head_oid } as const,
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

  it("states that creating never pushes, and quotes a review's text", () => {
    const create = describePrAction(
      { kind: "create", title: " Add search ", body: "", base: "main", draft: true },
      "acme/gitpulse",
      { headBranch: "feat/search" },
    );
    expect(create.message).toContain("Open a draft pull request from feat/search into main?");
    expect(create.message).toContain("Waylode does not push");
    const review = describePrAction(
      { kind: "review", number: 7, verdict: "request_changes", body: "Please add tests" },
      "acme/gitpulse",
      { pr },
    );
    expect(review.message).toContain("Request changes on #7 Add search?");
    expect(review.message).toContain("Please add tests");
    expect(review.destructive).toBe(false);
  });

  it("adapts confirmation titles, prefixes, and forge wording for GitLab merge requests", () => {
    const create = describePrAction(
      { kind: "create", title: "Add GitLab parity", body: "", base: "main", draft: false },
      "acme/core/app",
      { headBranch: "feat/gitlab", forgeKind: "git_lab" },
    );
    expect(create.title).toBe("Open Merge Request");
    expect(create.message).toContain("Open a merge request from feat/gitlab into main?");
    expect(create.message).toContain("published on GitLab (acme/core/app)");

    const merge = describePrAction(
      { kind: "merge", number: 7, method: "squash", delete_branch: true, head_oid: pr.head_oid },
      "acme/core/app",
      { pr, forgeKind: "git_lab" },
    );
    expect(merge.title).toBe("Merge Merge Request");
    expect(merge.destructive).toBe(true);
    expect(merge.message).toContain("Merge !7 Add search");
    expect(merge.message).toContain("deleted on GitLab after merge");
  });

  it("describes submit_pending_review and discard_pending_review confirmations", () => {
    const submit = describePrAction(
      {
        kind: "submit_pending_review",
        number: 7,
        review_id: "PRR_1",
        verdict: "approve",
        body: "LGTM",
        pending_count: 2,
      },
      "acme/gitpulse",
      { pr },
    );
    expect(submit.destructive).toBe(false);
    expect(submit.message).toContain("2 pending inline comments will be published");
    expect(submit.message).toContain("LGTM");
    expect(submit.message).toContain("published on GitHub (acme/gitpulse)");

    const discard = describePrAction(
      {
        kind: "discard_pending_review",
        number: 7,
        review_id: "PRR_1",
        pending_count: 2,
      },
      "acme/gitpulse",
      { pr },
    );
    expect(discard.destructive).toBe(true);
    expect(discard.message).toContain("Discard your pending review on #7 Add search?");
    expect(discard.message).toContain("2 pending draft comments on GitHub (acme/gitpulse)");
  });

  it("includes verdict, inline comment count, and pinned head commit for batched inline reviews", () => {
    const confirmation = describePrAction(
      {
        kind: "review",
        number: 7,
        verdict: "request_changes",
        body: "Please address these notes",
        head_oid: pr.head_oid,
        comments: [
          { path: "src/a.ts", line: 12, side: "RIGHT", body: "Check null case" },
          { path: "src/b.ts", line: 24, side: "LEFT", body: "Avoid deleting guard" },
        ],
      },
      "acme/gitpulse",
      { pr },
    );
    expect(confirmation.title).toBe("Publish Review");
    expect(confirmation.confirmLabel).toBe("Publish to GitHub");
    expect(confirmation.destructive).toBe(false);
    expect(confirmation.message).toContain("Request changes on #7 Add search?");
    expect(confirmation.message).toContain("Includes 2 inline comments pinned to ccccccc.");
    expect(confirmation.message).toContain("Please address these notes");
    expect(confirmation.message).toContain("published on GitHub (acme/gitpulse)");
  });
});

describe("reviewCommentsToInlinePayload", () => {
  it("maps old/new/ctx sides and multi-line ranges into GitHub inline comments", () => {
    const payload = reviewCommentsToInlinePayload([
      {
        id: "1",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/a.ts",
        startLine: 10,
        endLine: 10,
        side: "old",
        snippet: "- old",
        note: "Why removed?",
        createdAt: 1,
      },
      {
        id: "2",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/b.ts",
        startLine: 20,
        endLine: 23,
        side: "new",
        snippet: "+ new",
        note: "Extract helper",
        createdAt: 2,
      },
    ]);
    expect(payload).toEqual([
      { path: "src/a.ts", line: 10, side: "LEFT", body: "Why removed?" },
      {
        path: "src/b.ts",
        line: 23,
        side: "RIGHT",
        start_line: 20,
        start_side: "RIGHT",
        body: "Extract helper",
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
    const result = await openPullRequestWorktree("/repo", 7);
    expect(result.output).toEqual(opened);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_github_open_pr_worktree", {
      repoPath: "/repo",
      number: 7,
      cowCaches: true,
      runHooks: false,
    });
  });

  it("keeps in-place checkout as a separate command", async () => {
    invoke.mockResolvedValue({ policy: null, output: "Switched" });
    await checkoutPullRequestInPlace("/repo", 7);
    expect(invoke).toHaveBeenCalledWith("cmd_github_checkout_pr", { repoPath: "/repo", number: 7 });
  });

  it("rejects with the backend's refusal and records nothing", async () => {
    invoke.mockRejectedValue(new Error("Worktree path already exists: /x"));
    await expect(openPullRequestWorktree("/repo", 7)).rejects.toThrow("already exists");
  });

  it("routes thread replies and resolve toggles through cmd_github_pr_thread_action", async () => {
    invoke.mockResolvedValue({ policy: null, output: '{"data":{}}' });
    await runPrThreadAction("/repo", { kind: "reply", thread_id: "PRRT_1", body: "Fixed" });
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_thread_action", {
      repoPath: "/repo",
      action: { kind: "reply", thread_id: "PRRT_1", body: "Fixed" },
    });

    await runPrThreadAction("/repo", { kind: "resolve", thread_id: "PRRT_1" });
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_thread_action", {
      repoPath: "/repo",
      action: { kind: "resolve", thread_id: "PRRT_1" },
    });
  });
});
