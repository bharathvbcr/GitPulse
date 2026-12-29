// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import type { CheckRunAnnotation } from "../../github/types";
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
const annotation = (path: string, line: number, over: Partial<CheckRunAnnotation> = {}): CheckRunAnnotation => ({
  path,
  start_line: line,
  end_line: line,
  annotation_level: "failure",
  title: "",
  message: "Expected 3",
  ...over,
});
const draw = (props: Record<string, unknown>) => render(PullRequestDiffViewer, { props: { patch, ...props } }).body;
const count = (body: string, id: string) => body.split(`data-testid="${id}"`).length - 1;

describe("check annotations in the pull request diff", () => {
  for (const initialViewMode of ["unified", "split"] as const) {
    it(`marks the line they name, their file, and says what they said (${initialViewMode})`, () => {
      const body = draw({ initialViewMode, annotations: [annotation("src/a.ts", 5), annotation("src/other.ts", 5)] });
      expect(count(body, "pr-diff-line-annotation")).toBe(1);
      expect(count(body, "pr-diff-file-annotation-count")).toBe(1);
      expect(count(body, "pr-diff-check-annotation")).toBe(1);
      expect(body).toContain("Expected 3");
      expect(body).toContain("src/a.ts:5");
    });
  }

  it("still lists one whose line the diff does not show", () => {
    const body = draw({ annotations: [annotation("src/a.ts", 40)] });
    expect(count(body, "pr-diff-line-annotation")).toBe(0);
    expect(count(body, "pr-diff-check-annotation")).toBe(1);
  });

  it("shows none on a commit range, whose lines are numbered at another commit", () => {
    const body = draw({ annotations: [annotation("src/a.ts", 5)], activeRange: { mode: "commit", headSha: "a".repeat(40) } });
    expect(body).not.toContain("Expected 3");
  });
});
