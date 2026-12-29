// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import ReviewThreadCard from "./ReviewThreadCard.svelte";
import type { PullRequestReviewComment, PullRequestReviewThread } from "../../github/types";

const comment: PullRequestReviewComment = {
  id: "c1", author: "ada", body: "Why?", body_truncated: false, path: "a.rs", line: 1,
  created_at: "2026-01-01T00:00:00Z", url: "https://github.com/o/r/pull/7#discussion_r1",
};
const thread: PullRequestReviewThread = {
  id: "t1", path: "a.rs", line: 1, original_line: 1, start_line: null, diff_side: "RIGHT",
  is_resolved: false, is_outdated: false, resolved_by: "", diff_hunk: "", comments: [comment], comments_truncated: false,
};
const html = (more: Partial<PullRequestReviewThread>) => render(ReviewThreadCard, { props: { thread: { ...thread, ...more } } }).body;

describe("ReviewThreadCard", () => {
  it("says how much of a long thread it shows, and offers the rest on GitHub", () => {
    const long = html({ comments_truncated: true });
    expect(long).toContain("Only the first 1 comments are shown.");
    expect(long).toContain("Read the rest on GitHub");
    expect(html({})).not.toContain("Only the first");
  });

  it("says so when a thread's comments did not come", () => {
    expect(html({ comments: [] })).toContain("The comments in this thread");
  });

  it("spells out characters that would reorder or hide a file's path", () => {
    const shown = render(ReviewThreadCard, {
      props: { thread: { ...thread, path: "src/\u202Egnp.exe\u0007" }, showLocation: true },
    }).body;
    expect(shown).toContain("src/\\u202egnp.exe\\u0007:1");
    expect(shown).not.toContain("\u202E");
  });

  it("renders fenced suggestion blocks as diff previews with Apply suggestion when actionable", () => {
    const hunk = "@@ -1,1 +1,1 @@\n-const x = 1;\n+const x = 2;";
    const suggestedComment: PullRequestReviewComment = {
      ...comment,
      body: "Use 3 instead:\n```suggestion\nconst x = 3;\n```",
    };
    const body = render(ReviewThreadCard, {
      props: {
        thread: { ...thread, diff_hunk: hunk, comments: [suggestedComment] },
        onApplySuggestion: async () => ({ ok: true, message: "Applied" }),
      },
    }).body;
    expect(body).toContain('data-testid="review-suggestion-block"');
    expect(body).toContain('data-suggestion-line="del"');
    expect(body).toContain("- const x = 2;");
    expect(body).toContain('data-suggestion-line="add"');
    expect(body).toContain("+ const x = 3;");
    expect(body).toContain('data-testid="apply-suggestion-btn"');

    // Outdated threads still preview the suggestion diff, but omit the Apply button.
    const outdated = render(ReviewThreadCard, {
      props: {
        thread: { ...thread, is_outdated: true, diff_hunk: hunk, comments: [suggestedComment] },
        onApplySuggestion: async () => ({ ok: true, message: "Applied" }),
      },
    }).body;
    expect(outdated).toContain('data-testid="review-suggestion-block"');
    expect(outdated).not.toContain('data-testid="apply-suggestion-btn"');
  });

  it("writes out what nobody can see in a suggestion, and does not offer to apply it", () => {
    const card = (line: string) =>
      render(ReviewThreadCard, {
        props: {
          thread: {
            ...thread,
            diff_hunk: "@@ -1,1 +1,1 @@\n-const x = 1;\n+const x = 2;",
            comments: [{ ...comment, body: `\`\`\`suggestion\n${line}\n\`\`\`` }],
          },
          onApplySuggestion: async () => ({ ok: true, message: "Applied" }),
        },
      }).body;
    const hidden = card("const x = \u202E3;");
    expect(hidden).toContain("\\u{202e}</span>");
    expect(hidden).not.toContain("\u202E");
    expect(hidden).toContain('data-testid="suggestion-refused"');
    expect(hidden).not.toContain('data-testid="apply-suggestion-btn"');

    const emoji = card("const x = '\u{1F469}\u200D\u{1F467}';");
    expect(emoji).toContain('data-testid="apply-suggestion-btn"');
    expect(emoji).not.toContain("data-unseen-character");
  });
});
