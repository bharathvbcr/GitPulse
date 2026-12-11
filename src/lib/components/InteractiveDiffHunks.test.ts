import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import InteractiveDiffHunks from "./InteractiveDiffHunks.svelte";
import type { MaviHunk } from "../mavi/types";
import type { ReviewComment } from "../diff/reviewComments";
import { parseUnifiedDiff } from "../diff/wordDiff";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "InteractiveDiffHunks.svelte"),
  "utf8",
);

const sampleHunks: MaviHunk[] = [
  {
    oldStart: 10,
    oldLines: 3,
    newStart: 10,
    newLines: 4,
    lines: [
      " const a = 1;",
      "-const b = 2;",
      "+const b = 3;",
      "+const c = 4;",
      " return a + b;",
    ],
  },
];

describe("InteractiveDiffHunks", () => {
  it("compiles with zero Svelte warnings and stays decoupled from repoStore and maviStore", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "InteractiveDiffHunks.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).not.toMatch(/from\s+["'][^"']*repoStore/);
    expect(source).not.toMatch(/from\s+["'][^"']*maviStore/);
  });

  it("renders interactive hunks with gutter checkboxes, comment pills, and inline comment badges", () => {
    const comments: ReviewComment[] = [
      {
        id: "c-1",
        scopeKey: "mavi:thread-1",
        filePath: "src/app.ts",
        startLine: 11,
        endLine: 12,
        side: "new",
        snippet: "+const b = 3;\n+const c = 4;",
        note: "Keep b immutable here",
        createdAt: 1,
      },
    ];

    const { body } = render(InteractiveDiffHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/app.ts",
        comments,
        onAddComment: () => {},
        onUpdateComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="interactive-diff-hunks"');
    expect(body).toContain('data-readonly="false"');
    expect(body).toContain("@@ -10,3 +10,4 @@");
    expect(body).toContain('type="checkbox"');
    expect(body).toContain('data-testid="diff-line-comment-btn"');
    expect(body).toContain('data-testid="inline-comment-badge"');
    expect(body).toContain("Keep b immutable here");
  });

  it("disables gutter checkboxes, comment buttons, and hunk actions in read-only / proposed mode", () => {
    const { body } = render(InteractiveDiffHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/app.ts",
        numbered: false,
        readOnly: true,
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-readonly="true"');
    expect(body).toContain("Proposed: line numbers are known once it is applied");
    expect(body).not.toContain('type="checkbox"');
    expect(body).not.toContain('data-testid="diff-line-comment-btn"');
  });

  it("renders virtualized unified lines mode with controlled composer", () => {
    const lines = parseUnifiedDiff(
      [
        "diff --git a/src/app.ts b/src/app.ts",
        "--- a/src/app.ts",
        "+++ b/src/app.ts",
        "@@ -1,2 +1,2 @@",
        "-old line",
        "+new line",
        " ctx line",
      ].join("\n"),
    );

    const { body } = render(InteractiveDiffHunks, {
      props: {
        lines,
        virtualize: false,
        selectable: true,
        selectedLines: new Set([4]),
        onOpenCommentForLine: () => {},
        lineCommentCount: (idx: number) => (idx === 5 ? 2 : 0),
        composer: {
          filePath: "src/app.ts",
          startLine: 1,
          endLine: 1,
          side: "new",
          snippet: "+new line",
        },
        composerNote: "Needs a guard",
        onSubmitComposer: () => {},
        onCancelComposer: () => {},
      },
    });

    expect(body).toContain('data-testid="diff-line-comment-btn"');
    expect(body).toContain('data-testid="diff-comment-composer"');
    expect(body).toContain("Review comment · src/app.ts:1");
  });
});
