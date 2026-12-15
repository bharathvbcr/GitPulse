import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  checkoutPullRequestInPlace,
  confirmAndReplyReviewThread,
  confirmAndResolveReviewThread,
  confirmAndSubmitReviewBatch,
  describePrAction,
  describePrWorktree,
  describeReviewBatch,
  describeThreadReply,
  describeThreadResolve,
  loadPrReviewState,
  openPullRequestWorktree,
  type PrWorktreeOpened,
} from "./prActions";
import type { PullRequestDetail } from "./types";

const invoke = vi.hoisted(() => vi.fn());
const askConfirm = vi.hoisted(() => vi.fn(async () => true));
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/modalStore", () => ({ askConfirm: (...args: unknown[]) => askConfirm(...args) }));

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
});

describe("GraphQL review batching and thread mutations", () => {
  beforeEach(() => {
    invoke.mockReset();
    askConfirm.mockReset();
    askConfirm.mockResolvedValue(true);
  });

  it("describes batched review submission with verdict, draft count, summary, and pinned head", () => {
    const confirmation = describeReviewBatch(
      {
        number: 7,
        pull_request_id: "PR_1",
        head_oid: pr.head_oid,
        verdict: "request_changes",
        body: "Please address these two items.",
        comments: [
          { path: "src/a.ts", line: 10, start_line: null, side: "RIGHT", start_side: null, body: "Fix 1" },
          { path: "src/b.ts", line: 22, start_line: 18, side: "RIGHT", start_side: "RIGHT", body: "Fix 2" },
        ],
        pending_review_id: null,
        discard_pending: false,
      },
      "acme/gitpulse",
      { pr },
    );
    expect(confirmation.destructive).toBe(false);
    expect(confirmation.message).toContain("Request changes on #7 Add search?");
    expect(confirmation.message).toContain("2 inline draft comments will be submitted in one batch.");
    expect(confirmation.message).toContain("Please address these two items.");
    expect(confirmation.message).toContain("Pinned to head commit ccccccc");
  });

  it("marks discarding a pending review as destructive", () => {
    const confirmation = describeReviewBatch(
      {
        number: 7,
        pull_request_id: "PR_1",
        head_oid: pr.head_oid,
        verdict: "comment",
        body: "",
        comments: [],
        pending_review_id: "PRR_1",
        discard_pending: true,
      },
      "acme/gitpulse",
      { pr, existingPendingCount: 3 },
    );
    expect(confirmation.destructive).toBe(true);
    expect(confirmation.message).toContain("3 pending inline comments");
  });

  it("confirms and invokes GraphQL review state, batch submit, thread reply, and thread resolve", async () => {
    invoke.mockResolvedValueOnce({
      pull_request_id: "PR_1",
      head_oid: pr.head_oid,
      viewer_login: "ada",
      threads: [],
      threads_truncated: false,
      pending_review: null,
    });
    const state = await loadPrReviewState("/repo", 7);
    expect(state.pull_request_id).toBe("PR_1");
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_review_state", { repoPath: "/repo", number: 7 });

    invoke.mockResolvedValueOnce({
      policy: null,
      output: { review_id: "PRR_2", state: "CHANGES_REQUESTED", url: "https://github.com/x", submitted_comments: 1 },
    });
    const batch = await confirmAndSubmitReviewBatch(
      "/repo",
      {
        number: 7,
        pull_request_id: "PR_1",
        head_oid: pr.head_oid,
        verdict: "request_changes",
        body: "Summary",
        comments: [{ path: "src/a.ts", line: 10, start_line: null, side: "RIGHT", start_side: null, body: "Fix" }],
        pending_review_id: null,
        discard_pending: false,
      },
      "acme/gitpulse",
      { pr },
    );
    expect(batch?.output.submitted_comments).toBe(1);
    expect(askConfirm).toHaveBeenCalledTimes(1);

    invoke.mockResolvedValueOnce({ policy: null, output: { comment_id: "PRRC_9", url: "https://github.com/y" } });
    expect(describeThreadReply({ number: 7, body: "Done" }, "acme/gitpulse", { pr }).message).toContain("Done");
    await confirmAndReplyReviewThread(
      "/repo",
      { number: 7, threadId: "PRRT_1", body: "Done", pendingReviewId: null },
      "acme/gitpulse",
      { pr },
    );
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_reply_thread", {
      repoPath: "/repo",
      threadId: "PRRT_1",
      body: "Done",
      pendingReviewId: null,
    });

    invoke.mockResolvedValueOnce({ policy: null, output: { thread_id: "PRRT_1", is_resolved: true } });
    expect(describeThreadResolve({ number: 7, resolved: true }, "acme/gitpulse", { pr }).title).toBe(
      "Resolve Review Thread",
    );
    await confirmAndResolveReviewThread(
      "/repo",
      { number: 7, threadId: "PRRT_1", resolved: true },
      "acme/gitpulse",
      { pr },
    );
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_resolve_thread", {
      repoPath: "/repo",
      threadId: "PRRT_1",
      resolved: true,
    });
  });

  it("cancels outward review mutation without invoking backend when user declines confirmation", async () => {
    askConfirm.mockResolvedValueOnce(false);
    const res = await confirmAndResolveReviewThread(
      "/repo",
      { number: 7, threadId: "PRRT_1", resolved: true },
      "acme/gitpulse",
      { pr },
    );
    expect(res).toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });
});
