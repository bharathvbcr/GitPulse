// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { AiReview } from "../diff/aiReview";
import AiReviewPanel from "./AiReviewPanel.svelte";

const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");
const source = read("./AiReviewPanel.svelte");

const review = (over: Partial<AiReview> = {}): AiReview => ({
  summary: "Adds a check.",
  findings: [],
  generation: {
    text: "raw <b>answer</b>",
    model: "claude-opus-5-5",
    warnings: [] as string[],
  } as AiReview["generation"],
  skipped_files: [],
  skipped_total: 0,
  unparsed: false,
  ...over,
});

describe("AiReviewPanel", () => {
  it("offers the button, disabled with a reason, while no model is ready", () => {
    const { body } = render(AiReviewPanel, { props: { repoPath: "/r", target: { kind: "working_tree" } } });
    expect(body).toContain("Review with AI");
    expect(body).toMatch(/<button[^>]*data-testid="ai-review-start"[^>]*disabled/);
    expect(body).not.toContain('data-testid="ai-review-result"');
  });

  it("renders everything a model wrote as text, never as markup", () => {
    const { body } = render(AiReviewPanel, {
      props: {
        review: review({
          summary: "<img src=x onerror=alert(1)>",
          findings: [
            {
              id: "finding-0",
              file_path: "a.ts",
              start_line: null,
              end_line: null,
              side: "new",
              severity: "high",
              category: "bug",
              title: "<script>x()</script>",
              body: "[link](https://example.com)",
              suggestion: "<b>fix</b>",
              anchor: "file",
            },
          ],
        }),
      },
    });
    expect(body).not.toContain("<img");
    expect(body).not.toContain("<script>x");
    expect(body).not.toContain("<b>fix");
    expect(body).not.toContain("<a ");
    expect(body).toContain("&lt;b>fix");
    expect(body).toContain("Nothing was approved or posted.");
    expect(body).not.toContain('data-testid="ai-review-start"');
    expect(source).not.toContain("{@html");
  });

  it("does not call an unreadable answer a clean one, and names what was not reviewed", () => {
    const unread = render(AiReviewPanel, { props: { review: review({ unparsed: true, summary: "" }) } }).body;
    expect(unread).toContain("says nothing about the change");
    expect(unread).not.toContain("reported no problems");
    const partial = render(AiReviewPanel, {
      props: { review: review({ skipped_files: ["big.ts"], skipped_total: 1 }) },
    }).body;
    expect(partial).toContain("Not reviewed: big.ts.");
  });

  it("drops the result and a running request when the diff changes", () => {
    const effect = source.slice(source.indexOf("$effect(() => {"), source.indexOf("async function start"));
    expect(effect).toContain("void targetKey;");
    expect(effect).toContain("guard?.cancel();");
    expect(effect).toContain("made = null;");
  });

  it("is offered on a commit, a pull request's files and the uncommitted diff", () => {
    expect(read("./CommitDetails.svelte")).toContain('target={{ kind: "commit", commit_id: commitId }}');
    expect(read("./github/PullRequestDetail.svelte")).toContain(
      'target={{ kind: "pull_request", number, head_oid: detail.head_oid }}',
    );
    const diff = read("./DiffViewer.svelte");
    expect(diff).toContain('target={{ kind: "working_tree" }}');
    expect(diff).toContain('data-testid="diff-ai-review"');
    // The panel asks as it opens, so it must not open again without a click.
    expect(diff).toContain("if (!reviewsWorkingTree) aiReviewRun = 0;");
  });
});
