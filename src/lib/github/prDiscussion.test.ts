import { describe, expect, it } from "vitest";
import { splitUnifiedPatch } from "../diff/unifiedPatch";
import {
  anchorReviewThreads,
  buildDiscussionTimeline,
  discussionTruncationSummary,
  formatDiscussionTimestamp,
  formatReviewState,
} from "./prDiscussion";
import type { PullRequestDiscussion, PullRequestReviewThread } from "./types";

const SAMPLE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,3 +10,4 @@ export function check() {",
  "   const ok = true;",
  "-  return false;",
  "+  if (!ok) throw new Error('bad');",
  "+  return ok;",
  " }",
].join("\n");

function makeThread(overrides: Partial<PullRequestReviewThread> = {}): PullRequestReviewThread {
  return {
    id: "PRRT_1",
    path: "src/auth.ts",
    line: 11,
    original_line: 11,
    diff_side: "RIGHT",
    is_resolved: false,
    is_outdated: false,
    comments: [
      {
        id: "PRRC_1",
        author: "bob",
        body: "Use a typed error.",
        body_truncated: false,
        created_at: "2026-10-01T10:05:00Z",
        url: "",
      },
    ],
    comments_truncated: false,
    ...overrides,
  };
}

describe("prDiscussion helpers", () => {
  it("merges comments, reviews, and review threads chronologically", () => {
    const discussion: PullRequestDiscussion = {
      number: 42,
      comments: [
        {
          id: "IC_1",
          author: "ada",
          body: "Opening note",
          body_truncated: false,
          created_at: "2026-10-01T10:00:00Z",
          url: "",
        },
      ],
      reviews: [
        {
          id: "PRR_1",
          author: "carol",
          state: "APPROVED",
          body: "LGTM",
          body_truncated: false,
          submitted_at: "2026-10-01T10:10:00Z",
          url: "",
        },
      ],
      review_threads: [makeThread()],
      comments_truncated: false,
      reviews_truncated: false,
      threads_truncated: false,
    };

    const timeline = buildDiscussionTimeline(discussion);
    expect(timeline.map((item) => item.kind)).toEqual(["comment", "thread", "review"]);
  });

  it("anchors RIGHT and LEFT threads to matching diff lines and puts outdated or missing threads in unanchored", () => {
    const files = splitUnifiedPatch(SAMPLE_PATCH);
    const rightThread = makeThread({ id: "t-right", line: 11, diff_side: "RIGHT" });
    const leftThread = makeThread({ id: "t-left", line: 11, diff_side: "LEFT" });
    const outdatedThread = makeThread({ id: "t-outdated", line: 11, is_outdated: true });
    const missingLineThread = makeThread({ id: "t-missing", line: 999, diff_side: "RIGHT" });

    const anchored = anchorReviewThreads(files, [
      rightThread,
      leftThread,
      outdatedThread,
      missingLineThread,
    ]);

    // Line idx 1 is `-  return false;` (oldLine=11), line idx 2 is `+  if (!ok)...` (newLine=11)
    expect(anchored.byRowKey.get("0:src/auth.ts:0:1")?.map((t) => t.id)).toEqual(["t-left"]);
    expect(anchored.byRowKey.get("0:src/auth.ts:0:2")?.map((t) => t.id)).toEqual(["t-right"]);
    expect(anchored.countByFile.get("src/auth.ts")).toBe(2);
    expect(anchored.unanchored.map((t) => t.id)).toEqual(["t-outdated", "t-missing"]);
  });

  it("formats review states, timestamps, and truncation summaries", () => {
    expect(formatReviewState("APPROVED")).toEqual({ label: "Approved", tone: "ok" });
    expect(formatReviewState("CHANGES_REQUESTED")).toEqual({ label: "Changes requested", tone: "danger" });
    expect(formatDiscussionTimestamp("2026-10-01T10:00:00Z", Math.floor(Date.parse("2026-10-01T10:05:00Z") / 1000))).toBe("5m ago");
    expect(
      discussionTruncationSummary({
        number: 1,
        comments: [],
        reviews: [],
        review_threads: [],
        comments_truncated: true,
        reviews_truncated: false,
        threads_truncated: true,
      }),
    ).toContain("comments, review threads");
  });
});
