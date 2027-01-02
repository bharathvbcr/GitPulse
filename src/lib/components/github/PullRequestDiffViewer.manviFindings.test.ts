// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import type { ManviReviewFinding } from "../../github/manviReview";
import PullRequestDiffViewer from "./PullRequestDiffViewer.svelte";

const patch = [
  "diff --git a/src/a.ts b/src/a.ts",
  "--- a/src/a.ts",
  "+++ b/src/a.ts",
  "@@ -4,3 +4,3 @@",
  " four",
  "-old five",
  "+five",
  " six",
  "",
].join("\n");

const finding = (over: Partial<ManviReviewFinding> = {}): ManviReviewFinding => ({
  id: "f-1",
  severity: "high",
  summary: "Empty bearer token fallback",
  note: "Return an explicit configuration error instead.",
  quote: "let token = env::var(...).unwrap_or_default();",
  persona: "security",
  confidence: "high",
  path: "src/a.ts",
  line: 5,
  line_at_head: true,
  ...over,
});

const draw = (props: Record<string, unknown>) =>
  render(PullRequestDiffViewer, { props: { patch, ...props } }).body;
const count = (body: string, id: string) => body.split(`data-testid="${id}"`).length - 1;

describe("inline Manvi findings in the pull request diff", () => {
  for (const initialViewMode of ["unified", "split"] as const) {
    it(`renders anchored findings inline under their diff line with confidence and actions (${initialViewMode})`, () => {
      const body = draw({
        initialViewMode,
        manviFindings: [finding()],
        onDismissManviFinding: () => {},
        onPostManviFinding: () => {},
        onSendManviFinding: () => {},
      });
      expect(count(body, "pr-diff-manvi-finding")).toBe(1);
      expect(count(body, "pr-diff-file-manvi-count")).toBe(1);
      expect(body).toContain("Empty bearer token fallback");
      expect(body).toContain("Confidence: High");
      expect(body).toContain("Post to GitHub review");
      expect(body).toContain("Send to agent");
      expect(body).toContain("Dismiss");
    });
  }

  it("collects unanchored findings and off-diff lines in the collapsible unanchored tray", () => {
    const body = draw({
      manviFindings: [
        finding({ id: "anchored", path: "src/a.ts", line: 5, summary: "Anchored issue" }),
        finding({ id: "unanchored-id", path: "src/a.ts", line: 5, summary: "Flagged unanchored" }),
        finding({ id: "off-line", path: "src/a.ts", line: 99, summary: "Off-hunk line issue" }),
        finding({ id: "no-path", path: "", line: null, summary: "Cross-file issue" }),
      ],
      manviUnanchoredIds: ["unanchored-id"],
      onDismissManviFinding: () => {},
      onJumpToManviFinding: () => {},
    });
    expect(count(body, "pr-diff-manvi-finding")).toBe(1);
    expect(count(body, "pr-diff-unanchored-findings")).toBe(1);
    expect(body).toContain("Unanchored findings (3)");
    expect(body).toContain("Flagged unanchored");
    expect(body).toContain("Off-hunk line issue");
    expect(body).toContain("Cross-file issue");
    expect(body).toContain("Jump to line");
  });

  it("renders Manvi text as plain text with zero raw HTML injection", () => {
    const body = draw({
      manviFindings: [
        finding({
          summary: "<script>alert(1)</script>",
          note: "<img src=x onerror=alert(2)>",
          quote: "<b>raw</b>",
        }),
      ],
    });
    expect(body).not.toContain("<script>alert");
    expect(body).not.toContain("<img src=x");
    expect(body).not.toContain("<b>raw");
  });

  it("hides inline Manvi findings when viewing a commit range instead of the full diff", () => {
    const body = draw({
      manviFindings: [finding()],
      activeRange: { mode: "commit", headSha: "a".repeat(40) },
    });
    expect(count(body, "pr-diff-manvi-finding")).toBe(0);
  });
});
