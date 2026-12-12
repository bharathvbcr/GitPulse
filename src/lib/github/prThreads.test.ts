import { describe, expect, it } from "vitest";
import {
  buildPrConversationTimeline,
  formatReviewState,
  partitionReviewThreads,
} from "./prThreads";
import type { PullRequestCommentThread, PullRequestDetail } from "./types";

const SAMPLE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,3 +10,4 @@ export function check() {",
  "   const ok = true;",
  "-  if (!ok) return false;",
  "+  if (!ok) throw new Error('bad');",
  "+  console.debug('checked');",
  "   return ok;",
  "}",
].join("\n");

function makeThread(overrides: Partial<PullRequestCommentThread>): PullRequestCommentThread {
  return {
    root_id: 1,
    path: "src/auth.ts",
    line: 11,
    original_line: 11,
    side: "RIGHT",
    comments: [
      {
        id: 1,
        in_reply_to_id: null,
        path: "src/auth.ts",
        line: 11,
        original_line: 11,
        side: "RIGHT",
        author: "maya",
        body: "Inline note",
        body_truncated: false,
        created_at: "2026-12-09T10:00:00Z",
        updated_at: "2026-12-09T10:00:00Z",
        html_url: "https://github.com/acme/repo/pull/42#discussion_r1",
      },
    ],
    ...overrides,
  };
}

describe("partitionReviewThreads", () => {
  it("anchors threads matching RIGHT added, LEFT deleted, and context lines, and puts outdated/outside threads in unanchored", () => {
    const addedThread = makeThread({ root_id: 10, line: 11, side: "RIGHT" });
    const deletedThread = makeThread({ root_id: 11, line: 11, side: "LEFT" });
    const ctxThread = makeThread({ root_id: 12, line: 10, side: "RIGHT" });
    const outdatedThread = makeThread({ root_id: 13, line: null, original_line: 44, side: "RIGHT" });
    const outsideDiffThread = makeThread({ root_id: 14, path: "src/other.ts", line: 99, original_line: 99, side: "RIGHT" });

    const { anchored, unanchored } = partitionReviewThreads(SAMPLE_PATCH, [
      addedThread,
      deletedThread,
      ctxThread,
      outdatedThread,
      outsideDiffThread,
    ]);

    expect(anchored.map((t) => t.root_id)).toEqual([10, 11, 12]);
    expect(unanchored.map((t) => t.root_id)).toEqual([13, 14]);
  });
});

describe("buildPrConversationTimeline & formatReviewState", () => {
  it("merges comments and reviews chronologically", () => {
    const detail: PullRequestDetail = {
      number: 42,
      title: "Fix auth",
      state: "OPEN",
      url: "https://github.com/acme/repo/pull/42",
      is_draft: false,
      author: "ada",
      head_ref: "fix/auth",
      base_ref: "main",
      head_oid: "a".repeat(40),
      body: "PR body",
      body_truncated: false,
      additions: 2,
      deletions: 1,
      changed_files: 1,
      mergeable: "MERGEABLE",
      merge_state: "CLEAN",
      review_decision: "APPROVED",
      ci_status: "success",
      comments: [
        {
          id: "IC_1",
          author: "alice",
          body: "First comment",
          body_truncated: false,
          created_at: "2026-12-09T09:00:00Z",
          updated_at: "2026-12-09T09:00:00Z",
          url: "https://github.com/acme/repo/pull/42#issuecomment-1",
        },
        {
          id: "IC_2",
          author: "charlie",
          body: "Follow-up",
          body_truncated: false,
          created_at: "2026-12-09T11:00:00Z",
          updated_at: "2026-12-09T11:00:00Z",
          url: "https://github.com/acme/repo/pull/42#issuecomment-2",
        },
      ],
      comments_truncated: false,
      reviews: [
        {
          id: "PRR_1",
          author: "bob",
          body: "Looks solid",
          body_truncated: false,
          state: "APPROVED",
          submitted_at: "2026-12-09T10:00:00Z",
        },
      ],
      reviews_truncated: false,
    };

    const timeline = buildPrConversationTimeline(detail);
    expect(timeline.map((e) => (e.kind === "comment" ? e.comment.id : e.review.id))).toEqual([
      "IC_1",
      "PRR_1",
      "IC_2",
    ]);
    expect(formatReviewState("APPROVED")).toEqual({ label: "Approved", tone: "ok" });
    expect(formatReviewState("CHANGES_REQUESTED")).toEqual({ label: "Changes requested", tone: "danger" });
  });
});
