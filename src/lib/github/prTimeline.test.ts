import { describe, expect, it } from "vitest";
import {
  applyThreadReply,
  applyThreadResolved,
  applyTopLevelComment,
  diffHunkPreview,
  filterTimelineEvents,
  formatReviewThreadForAgent,
  toInlineReviewComments,
} from "./prTimeline";
import type { PrReviewThread, PullRequestTimeline } from "./types";

const unresolvedThread: PrReviewThread = {
  id: "PRRT_1",
  path: "src/auth.ts",
  line: 14,
  original_line: 14,
  start_line: null,
  diff_side: "RIGHT",
  is_resolved: false,
  is_outdated: false,
  diff_hunk: [
    "@@ -10,4 +10,6 @@ export function check() {",
    " const a = 1;",
    " const b = 2;",
    "+const token = readToken();",
    "+if (!token) return false;",
    " return true;",
  ].join("\n"),
  created_at: "2026-12-01T11:30:00Z",
  comments: [
    {
      id: "PRRC_1",
      author: "carol",
      body: "Handle missing token explicitly.",
      created_at: "2026-12-01T11:30:00Z",
      url: "https://github.com/acme/repo/pull/7#discussion_r1",
    },
  ],
  comments_truncated: false,
};

const resolvedThread: PrReviewThread = {
  ...unresolvedThread,
  id: "PRRT_2",
  path: "src/old.ts",
  line: 5,
  is_resolved: true,
  created_at: "2026-12-01T10:30:00Z",
};

const sampleTimeline: PullRequestTimeline = {
  number: 7,
  events: [
    {
      id: "commit-1",
      kind: "commit",
      created_at: "2026-12-01T10:00:00Z",
      author: "ada",
      title: "feat: add auth check",
      body: "",
      oid: "1111111",
      state: null,
      url: null,
      thread_id: null,
    },
    {
      id: "check-1",
      kind: "check",
      created_at: "2026-12-01T10:05:00Z",
      author: "",
      title: "CI / test",
      body: "",
      oid: null,
      state: "passed",
      url: "https://github.com/acme/repo/runs/1",
      thread_id: null,
    },
    {
      id: "thread-event-PRRT_2",
      kind: "review_thread",
      created_at: "2026-12-01T10:30:00Z",
      author: "carol",
      title: "src/old.ts",
      body: "Handle missing token explicitly.",
      oid: null,
      state: "RESOLVED",
      url: null,
      thread_id: "PRRT_2",
    },
    {
      id: "thread-event-PRRT_1",
      kind: "review_thread",
      created_at: "2026-12-01T11:30:00Z",
      author: "carol",
      title: "src/auth.ts",
      body: "Handle missing token explicitly.",
      oid: null,
      state: "UNRESOLVED",
      url: null,
      thread_id: "PRRT_1",
    },
  ],
  review_threads: [unresolvedThread, resolvedThread],
  checks: [
    {
      name: "CI / test",
      status: "COMPLETED",
      conclusion: "SUCCESS",
      outcome: "passed",
      details_url: "https://github.com/acme/repo/runs/1",
      completed_at: "2026-12-01T10:05:00Z",
    },
  ],
  unresolved_thread_count: 1,
  resolved_thread_count: 1,
  truncated: false,
  truncation_notice: null,
};

describe("prTimeline helpers", () => {
  it("filters events by all, unresolved, resolved, and checks", () => {
    expect(filterTimelineEvents(sampleTimeline, "all")).toHaveLength(4);
    expect(filterTimelineEvents(sampleTimeline, "unresolved").map((e) => e.thread_id)).toEqual([
      "PRRT_1",
    ]);
    expect(filterTimelineEvents(sampleTimeline, "resolved").map((e) => e.thread_id)).toEqual([
      "PRRT_2",
    ]);
    expect(filterTimelineEvents(sampleTimeline, "checks").map((e) => e.title)).toEqual([
      "CI / test",
    ]);
  });

  it("extracts the trailing 3 non-header lines for diff hunk previews", () => {
    expect(diffHunkPreview(unresolvedThread.diff_hunk, 3)).toEqual([
      "+const token = readToken();",
      "+if (!token) return false;",
      " return true;",
    ]);
  });

  it("synchronizes thread resolution, replies, and top-level comments in-place", () => {
    const resolved = applyThreadResolved(sampleTimeline, "PRRT_1", true);
    expect(resolved.unresolved_thread_count).toBe(0);
    expect(resolved.resolved_thread_count).toBe(2);
    expect(filterTimelineEvents(resolved, "unresolved")).toHaveLength(0);

    const replied = applyThreadReply(resolved, "PRRT_1", "Fixed in latest commit", "ada");
    const updatedThread = replied.review_threads.find((t) => t.id === "PRRT_1");
    expect(updatedThread?.comments).toHaveLength(2);
    expect(updatedThread?.comments[1]?.body).toBe("Fixed in latest commit");

    const commented = applyTopLevelComment(replied, "Ready for another look", "ada");
    expect(commented.events.at(-1)?.kind).toBe("comment");
    expect(commented.events.at(-1)?.body).toBe("Ready for another look");
  });

  it("maps local ReviewComments to GitHub REST inline review comment payloads", () => {
    const mapped = toInlineReviewComments([
      {
        id: "1",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 11,
        endLine: 13,
        side: "new",
        snippet: "+if (!ok)",
        note: "Use DomainError",
        createdAt: 1,
      },
      {
        id: "2",
        scopeKey: "pr:/repo:7:abc",
        filePath: "src/auth.ts",
        startLine: 9,
        endLine: 9,
        side: "old",
        snippet: "-old()",
        note: "Keep legacy fallback",
        createdAt: 2,
      },
    ]);
    expect(mapped).toEqual([
      {
        path: "src/auth.ts",
        line: 13,
        side: "RIGHT",
        body: "Use DomainError",
        start_line: 11,
        start_side: "RIGHT",
      },
      {
        path: "src/auth.ts",
        line: 9,
        side: "LEFT",
        body: "Keep legacy fallback",
      },
    ]);
  });

  it("formats a review thread into a bounded agent prompt", () => {
    const text = formatReviewThreadForAgent(unresolvedThread, 7);
    expect(text).toContain("PR #7");
    expect(text).toContain("src/auth.ts:14");
    expect(text).toContain("+if (!token) return false;");
    expect(text).toContain("@carol: Handle missing token explicitly.");
  });
});
