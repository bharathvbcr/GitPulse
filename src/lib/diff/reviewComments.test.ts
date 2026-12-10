import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  dispatchPrThreadsToAgent,
  formatPrThreadsForAgent,
  formatReviewSessionForAgent,
  prReviewSessionStore,
  reviewCommentsStore,
  toInlineReviewComments,
} from "./reviewComments";
import type { PrReviewThread } from "../github/types";

const SCOPE = "pr:/repo:19:deadbeef";

const THREAD: PrReviewThread = {
  id: "PRRT_1",
  path: "src/lib/auth.ts",
  line: 24,
  original_line: 24,
  start_line: 20,
  diff_side: "RIGHT",
  is_resolved: false,
  is_outdated: false,
  is_collapsed: false,
  comments: [
    {
      id: "PRRC_1",
      author: "linus",
      body: "Guard against expired tokens before refreshing.",
      created_at: "2026-10-01T11:00:00Z",
      updated_at: "2026-10-01T11:00:00Z",
      url: "https://github.com/acme/waylode/pull/19#discussion_r1",
      diff_hunk: "@@ -20,3 +20,5 @@\n+const token = getToken();",
      outdated: false,
    },
  ],
};

describe("bidirectional PR review session store", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope(SCOPE);
    prReviewSessionStore.clearScope(SCOPE);
  });

  it("syncs GitHub threads, tracks reply drafts, and applies replies and resolution", () => {
    prReviewSessionStore.syncThreads(SCOPE, [THREAD]);
    expect(prReviewSessionStore.threadsForScope(SCOPE)).toHaveLength(1);

    prReviewSessionStore.setReplyDraft(SCOPE, "PRRT_1", "Fixed in next commit");
    expect(prReviewSessionStore.replyDraft(SCOPE, "PRRT_1")).toBe("Fixed in next commit");

    prReviewSessionStore.applyThreadReply(SCOPE, "PRRT_1", {
      id: "PRRC_2",
      author: "ada",
      body: "Fixed in next commit",
      created_at: "2026-10-01T12:00:00Z",
      updated_at: "2026-10-01T12:00:00Z",
      url: "https://github.com/acme/waylode/pull/19#discussion_r2",
      diff_hunk: "",
      outdated: false,
    });
    expect(prReviewSessionStore.replyDraft(SCOPE, "PRRT_1")).toBe("");
    expect(prReviewSessionStore.threadsForScope(SCOPE)[0]?.comments).toHaveLength(2);

    prReviewSessionStore.applyThreadResolution(SCOPE, "PRRT_1", true);
    expect(prReviewSessionStore.threadsForScope(SCOPE)[0]?.is_resolved).toBe(true);
  });

  it("maps local draft comments into GraphQL inline review comments", () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: SCOPE,
      filePath: "src/a.ts",
      startLine: 10,
      endLine: 12,
      side: "new",
      note: "Extract helper",
    });
    const c2 = reviewCommentsStore.add({
      scopeKey: SCOPE,
      filePath: "src/b.ts",
      startLine: 5,
      endLine: 5,
      side: "old",
      note: "Keep fallback",
    });
    expect(c1 && c2).toBeTruthy();

    const mapped = toInlineReviewComments(reviewCommentsStore.forScope(SCOPE));
    expect(mapped).toEqual([
      { path: "src/a.ts", line: 12, start_line: 10, side: "RIGHT", body: "Extract helper" },
      { path: "src/b.ts", line: 5, start_line: null, side: "LEFT", body: "Keep fallback" },
    ]);
  });

  it("formats and dispatches GitHub review threads to terminal agent and Mavi", async () => {
    const formatted = formatPrThreadsForAgent([THREAD], { prNumber: 19 });
    expect(formatted).toContain("PR #19");
    expect(formatted).toContain("src/lib/auth.ts:20-24 (unresolved)");
    expect(formatted).toContain("@linus: Guard against expired tokens");

    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const termRes = await dispatchPrThreadsToAgent(
      [THREAD],
      { target: "terminal", checkout: "/repo", prNumber: 19 },
      { sendToTerminal, sendToMavi },
    );
    expect(termRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);

    const maviRes = await dispatchPrThreadsToAgent(
      [THREAD],
      { target: "mavi", checkout: "/repo", prNumber: 19 },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);
  });

  it("combines synced threads and local drafts in formatReviewSessionForAgent", () => {
    const draft = reviewCommentsStore.add({
      scopeKey: SCOPE,
      filePath: "src/lib/auth.ts",
      startLine: 30,
      endLine: 30,
      side: "new",
      note: "Add unit test",
    });
    const combined = formatReviewSessionForAgent(
      { drafts: draft ? [draft] : [], threads: [THREAD] },
      { prNumber: 19 },
    );
    expect(combined).toContain("@linus: Guard against expired tokens");
    expect(combined).toContain("Add unit test");
  });
});
