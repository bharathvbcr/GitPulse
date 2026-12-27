// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildTimeline,
  conversationNotices,
  groupThreads,
  hiddenLabel,
  hunkTail,
  isConversationEmpty,
  latestEntries,
  replyWindow,
  reviewStateFact,
  threadLineLabel,
  threadsWithin,
  unresolvedFact,
} from "./pullRequestTimeline";
import type { PrIssueComment, PrReviewEntry, PrReviewThread, PullRequestConversation } from "./types";

const comment = (id: string, created_at: string, over: Partial<PrIssueComment> = {}): PrIssueComment => ({
  id,
  author: "ada",
  author_association: "MEMBER",
  body: `body ${id}`,
  body_truncated: false,
  created_at,
  edited: false,
  minimized_reason: "",
  url: "",
  ...over,
});
const review = (id: string, submitted_at: string, over: Partial<PrReviewEntry> = {}): PrReviewEntry => ({
  id,
  author: "bea",
  state: "COMMENTED",
  body: "",
  body_truncated: false,
  submitted_at,
  commit_oid: "",
  url: "",
  ...over,
});
const thread = (id: string, over: Partial<PrReviewThread> = {}): PrReviewThread => ({
  id,
  path: "src/a.ts",
  line: 10,
  start_line: null,
  resolved: false,
  outdated: false,
  resolved_by: "",
  diff_hunk: "",
  comments: [{ id: `${id}-1`, author: "ada", body: "why?", body_truncated: false, created_at: "", url: "" }],
  comments_total: 1,
  ...over,
});
const conversation = (over: Partial<PullRequestConversation> = {}): PullRequestConversation => {
  const base = { comments: [], reviews: [], threads: [], ...over };
  return {
    available: true,
    number: 7,
    comments_total: base.comments.length,
    reviews_total: base.reviews.length,
    threads_total: base.threads.length,
    unresolved_threads: base.threads.filter((t) => !t.resolved).length,
    truncated: false,
    partial_sections: [],
    error: null,
    ...base,
  };
};
const day = (n: number) => `2026-12-${String(n).padStart(2, "0")}T00:00:00Z`;

describe("buildTimeline", () => {
  it("merges comments and reviews oldest first, undated ones last", () => {
    const entries = buildTimeline(
      conversation({
        comments: [comment("c2", day(3)), comment("c1", day(1))],
        reviews: [review("pending", "", { state: "PENDING", body: "draft" }), review("r1", day(2), { state: "APPROVED" })],
      }),
    );
    expect(entries.map((entry) => entry.key)).toEqual(["comment:c1", "review:r1", "comment:c2", "review:pending"]);
  });

  it("folds neighbouring reviews that only wrap inline comments, never a verdict or a cut body", () => {
    const entries = buildTimeline(
      conversation({
        reviews: [
          review("e1", day(1)),
          review("e2", day(2)),
          review("ok", day(3), { state: "APPROVED" }),
          review("cut", day(4), { body_truncated: true }),
          review("e3", day(5)),
        ],
      }),
    );
    expect(entries.map((entry) => (entry.kind === "envelopes" ? entry.reviews.length : entry.kind))).toEqual([2, "review", "review", 1]);
  });

  it("keeps keys unique when ids repeat or are missing, and stable when an entry arrives before them", () => {
    const list = [comment("", day(2)), comment("", day(2)), comment("x", day(2)), comment("x", day(2))];
    const keys = buildTimeline(conversation({ comments: list })).map((entry) => entry.key);
    expect(new Set(keys).size).toBe(4);
    const later = buildTimeline(conversation({ comments: [comment("new", day(1)), comment("y", day(2))] }));
    expect(later[1].key).toBe(buildTimeline(conversation({ comments: [comment("y", day(2))] }))[0].key);
  });
});

describe("latestEntries", () => {
  it("keeps the newest bodies and counts what it left out; entries without a body are free", () => {
    const entries = buildTimeline(
      conversation({
        comments: [1, 2, 3, 4].map((n) => comment(`c${n}`, day(n), n === 3 ? { minimized_reason: "SPAM" } : {})),
        reviews: [review("ok", day(5), { state: "APPROVED" })],
      }),
    );
    const cut = latestEntries(entries, 2);
    expect(cut.hidden).toBe(1);
    expect(cut.shown.map((entry) => entry.key)).toEqual(["comment:c2", "comment:c3", "comment:c4", "review:ok"]);
    expect(latestEntries(entries, 50).hidden).toBe(0);
  });
});

describe("threads", () => {
  it("groups by file with open ones first, and orders a file by line with the whole file on top", () => {
    const files = groupThreads([
      thread("done", { path: "a.ts", resolved: true }),
      thread("late", { path: "b.ts", line: 40 }),
      thread("file", { path: "b.ts", line: null }),
      thread("old", { path: "b.ts", line: 3, outdated: true }),
    ]);
    expect(files.map((file) => [file.path, file.unresolved])).toEqual([
      ["b.ts", 3],
      ["a.ts", 0],
    ]);
    expect(files[0].threads.map((item) => item.thread.id)).toEqual(["file", "old", "late"]);
  });

  it("holds threads back past the body budget and counts them", () => {
    const files = groupThreads([1, 2, 3].map((n) => thread(`t${n}`, { line: n })));
    const cut = threadsWithin(files, 2);
    expect(cut.hidden).toBe(1);
    expect(cut.shown[0].threads).toHaveLength(2);
    expect(threadsWithin(files, 0).shown[0].threads).toHaveLength(1);
  });

  it("folds the middle of a long thread", () => {
    const window = replyWindow([1, 2, 3, 4, 5, 6, 7], false);
    expect(window).toEqual({ head: [1], hidden: 2, tail: [4, 5, 6, 7] });
    expect(replyWindow([1, 2, 3], false).hidden).toBe(0);
    expect(replyWindow([1, 2, 3, 4, 5, 6, 7], true).head).toHaveLength(7);
  });

  it("shows the end of the hunk, without its header", () => {
    expect(hunkTail("@@ -1,2 +1,2 @@\n a\n-b\n+c\n", 2)).toEqual([
      { text: "-b", kind: "del" },
      { text: "+c", kind: "add" },
    ]);
    expect(hunkTail("")).toEqual([]);
  });

  it("names the place", () => {
    expect(threadLineLabel(thread("a", { line: null }))).toBe("Whole file");
    expect(threadLineLabel(thread("a", { start_line: 4 }))).toBe("Lines 4–10");
    expect(threadLineLabel(thread("a", { start_line: 10 }))).toBe("Line 10");
  });
});

describe("what is not shown", () => {
  it("is empty only for a complete answer with nothing in it", () => {
    expect(isConversationEmpty(conversation())).toBe(true);
    expect(isConversationEmpty(conversation({ partial_sections: ["comments"] }))).toBe(false);
    expect(isConversationEmpty(conversation({ truncated: true }))).toBe(false);
    expect(isConversationEmpty(conversation({ comments_total: 3 }))).toBe(false);
    expect(isConversationEmpty(conversation({ available: false }))).toBe(false);
  });

  it("names a section that failed, with GitHub's reason", () => {
    expect(conversationNotices(conversation({ partial_sections: ["threads"], error: "Forbidden" }))).toEqual([
      "Inline threads couldn't be read, so this is not everything.",
      "Forbidden",
    ]);
  });

  it("says how much of a cut list is shown, and that text was cut when no list was", () => {
    expect(conversationNotices(conversation({ comments: [comment("a", day(1))], comments_total: 230, truncated: true }))).toEqual([
      "Showing the latest 1 of 230 comments.",
    ]);
    expect(conversationNotices(conversation({ truncated: true }))[0]).toContain("left out");
    expect(conversationNotices(conversation())).toEqual([]);
  });

  it("never states an unresolved count it does not have", () => {
    expect(unresolvedFact(conversation({ partial_sections: ["threads"] }))?.tone).toBe("unknown");
    expect(unresolvedFact(conversation({ threads: [thread("a")], threads_total: 200 }))?.label).toBe("At least 1 unresolved");
    expect(unresolvedFact(conversation({ threads: [thread("a", { resolved: true })], threads_total: 200 }))?.tone).toBe("unknown");
    expect(unresolvedFact(conversation({ threads: [thread("a", { resolved: true })] }))?.label).toBe("All threads resolved");
    expect(unresolvedFact(conversation({ threads: [thread("a")] }))?.label).toBe("1 unresolved");
    expect(unresolvedFact(conversation())).toBeNull();
  });

  it("words states and reasons, and an unknown state is not a pass", () => {
    expect(reviewStateFact("CHANGES_REQUESTED").tone).toBe("danger");
    expect(reviewStateFact("NEW_STATE").tone).toBe("unknown");
    expect(hiddenLabel("OFF_TOPIC")).toBe("Hidden on GitHub as off topic");
  });
});
