import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

describe("UnifiedPatchView", () => {
  it("caps initial rendered lines and uses chunked expansion instead of unbounded rendering", () => {
    expect(source).not.toContain("Number.MAX_SAFE_INTEGER");
    expect(source).toContain("LINE_CHUNK_SIZE = 400");
    expect(source).toContain("MAX_RENDERED_LINES_PER_FILE = 2000");

    const { body } = render(UnifiedPatchView, {
      props: { patch: buildLargePatch(900) },
    });
    expect(body).toContain("Showing first 400 of 900 lines in big.ts");
    expect(body).toContain("Show 400 more");
    expect(body).not.toContain("const line401");
  });

  it("renders remote GitHub threads with resolved, outdated, pending badges and reply/resolve controls", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,2 +1,3 @@",
      " const a = 1;",
      "+const b = 2;",
      " export { a };",
    ].join("\n");

    const { body } = render(UnifiedPatchView, {
      props: {
        patch,
        allowGitHubTarget: true,
        defaultCommentTarget: "github",
        remoteThreads: [
          {
            id: "PRRT_1",
            path: "src/app.ts",
            line: 2,
            start_line: 1,
            diff_side: "RIGHT",
            start_diff_side: "RIGHT",
            is_resolved: false,
            is_outdated: false,
            comments: [
              {
                id: "PRRC_1",
                author: "coderabbitai",
                avatar_url: "",
                body: "Consider const assertion here.",
                created_at: "2026-12-15T00:00:00Z",
                url: "https://github.com/bharathvbcr/GitPulse/pull/1884#discussion_r1",
                is_pending: false,
              },
            ],
          },
          {
            id: "PRRT_2",
            path: "src/app.ts",
            line: 99,
            start_line: null,
            diff_side: "RIGHT",
            start_diff_side: null,
            is_resolved: true,
            is_outdated: true,
            comments: [
              {
                id: "PRRC_2",
                author: "bharathvbcr",
                avatar_url: "",
                body: "Pending draft on outdated line.",
                created_at: "2026-12-15T00:05:00Z",
                url: "",
                is_pending: true,
              },
            ],
          },
        ],
        onReplyThread: () => {},
        onToggleResolveThread: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-remote-thread"');
    expect(body).toContain("L1-L2");
    expect(body).toContain("coderabbitai");
    expect(body).toContain("Consider const assertion here.");
    expect(body).toContain('data-testid="unified-thread-reply-btn"');
    expect(body).toContain('data-testid="unified-thread-resolve-btn"');
    expect(body).toContain('data-testid="unified-outdated-threads"');
    expect(body).toContain('data-testid="unified-thread-pending-badge"');
    expect(body).toContain('data-testid="unified-thread-resolved-badge"');
    expect(body).toContain('data-testid="unified-thread-outdated-badge"');
  });
});
