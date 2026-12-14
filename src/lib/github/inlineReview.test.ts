import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReviewComment } from "../diff/reviewComments";
import {
  fetchPrReviewComments,
  formatThreadTimestamp,
  isResolvableThread,
  postPrReviewComment,
  setPrThreadResolved,
  submitPrBatchedReview,
  threadsAtPrLine,
  toBatchedReviewComments,
  type PrReviewThread,
} from "./inlineReview";

const mockInvoke = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

describe("inlineReview helpers and IPC client", () => {
  beforeEach(() => {
    mockInvoke.mockReset();
  });

  it("identifies GraphQL threads as resolvable and REST fallback threads as non-resolvable", () => {
    expect(isResolvableThread({ id: "PRRT_kwDOA1234" })).toBe(true);
    expect(isResolvableThread({ id: "rest-101" })).toBe(false);
    expect(isResolvableThread({ id: "" })).toBe(false);
    expect(isResolvableThread({ id: "   " })).toBe(false);
  });

  it("matches threads to diff lines by path, side, and line/original_line", () => {
    const threads: PrReviewThread[] = [
      {
        id: "PRRT_1",
        path: "src/auth.ts",
        line: 11,
        original_line: 11,
        side: "RIGHT",
        is_resolved: false,
        is_outdated: false,
        comments: [],
      },
      {
        id: "PRRT_2",
        path: "src/auth.ts",
        line: null,
        original_line: 10,
        side: "LEFT",
        is_resolved: true,
        is_outdated: true,
        comments: [],
      },
    ];

    expect(threadsAtPrLine(threads, "src/auth.ts", null, 11).map((t) => t.id)).toEqual(["PRRT_1"]);
    expect(threadsAtPrLine(threads, "src/auth.ts", 10, null).map((t) => t.id)).toEqual(["PRRT_2"]);
    expect(threadsAtPrLine(threads, "src/other.ts", null, 11)).toEqual([]);
  });

  it("maps local reviewCommentsStore drafts to GitHub batched review comments", () => {
    const drafts: ReviewComment[] = [
      {
        id: "1",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 10,
        endLine: 12,
        side: "new",
        snippet: "+if (!ok)",
        note: "Use typed error",
        createdAt: 1,
      },
      {
        id: "2",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/lib.ts",
        startLine: 4,
        endLine: 4,
        side: "old",
        snippet: "-old()",
        note: "Keep fallback",
        createdAt: 2,
      },
    ];

    expect(toBatchedReviewComments(drafts)).toEqual([
      { path: "src/auth.ts", line: 12, side: "RIGHT", body: "Use typed error" },
      { path: "src/lib.ts", line: 4, side: "LEFT", body: "Keep fallback" },
    ]);
  });

  it("formats ISO timestamps compactly", () => {
    expect(formatThreadTimestamp("2026-12-13T17:45:00Z")).toBe("2026-12-13 17:45");
    expect(formatThreadTimestamp("")).toBe("");
  });

  it("invokes all four Tauri inline review commands with expected argument shapes", async () => {
    mockInvoke.mockResolvedValue({ ok: true });

    await fetchPrReviewComments("/repo", 42);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_github_pr_review_comments", {
      repoPath: "/repo",
      number: 42,
    });

    await postPrReviewComment("/repo", {
      number: 42,
      path: "src/a.ts",
      line: 7,
      side: "RIGHT",
      body: "Nice catch",
      commit_id: "abcdef1234567",
    });
    expect(mockInvoke).toHaveBeenCalledWith("cmd_github_pr_post_review_comment", {
      repoPath: "/repo",
      input: {
        number: 42,
        path: "src/a.ts",
        line: 7,
        side: "RIGHT",
        body: "Nice catch",
        commit_id: "abcdef1234567",
      },
    });

    await setPrThreadResolved("/repo", "PRRT_1", true);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_github_pr_set_thread_resolved", {
      repoPath: "/repo",
      threadId: "PRRT_1",
      resolved: true,
    });

    await submitPrBatchedReview("/repo", {
      number: 42,
      commit_id: "abcdef1234567",
      event: "request_changes",
      body: "Please update",
      comments: [{ path: "src/a.ts", line: 7, side: "RIGHT", body: "Fix null" }],
    });
    expect(mockInvoke).toHaveBeenCalledWith("cmd_github_pr_submit_review", {
      repoPath: "/repo",
      input: {
        number: 42,
        commit_id: "abcdef1234567",
        event: "request_changes",
        body: "Please update",
        comments: [{ path: "src/a.ts", line: 7, side: "RIGHT", body: "Fix null" }],
      },
    });
  });
});
