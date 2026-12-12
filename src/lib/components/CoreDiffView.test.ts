import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import CoreDiffView from "./CoreDiffView.svelte";
import MaviChanges from "./mavi/MaviChanges.svelte";
import { reviewCommentsStore } from "../diff/reviewComments";
import type { ThreadState } from "../mavi/types";

const here = dirname(fileURLToPath(import.meta.url));
const coreSource = readFileSync(join(here, "CoreDiffView.svelte"), "utf8");
const maviChangesSource = readFileSync(join(here, "mavi/MaviChanges.svelte"), "utf8");

const SAMPLE_DIFF = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,3 +10,4 @@ export function validateToken(token: string)",
  "   if (!token) return false;",
  "-  return token.length > 8;",
  "+  if (token.length < 16) return false;",
  "+  return token.startsWith('gp_');",
  " }",
].join("\n");

describe("CoreDiffView extraction and Mavi integration", () => {
  it("compiles CoreDiffView.svelte and MaviChanges.svelte cleanly without warnings", () => {
    const core = compile(coreSource, { generate: "client", filename: "CoreDiffView.svelte" });
    expect(core.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    const mavi = compile(maviChangesSource, { generate: "client", filename: "MaviChanges.svelte" });
    expect(mavi.warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("decouples CoreDiffView from repoStore and graphStore", () => {
    expect(coreSource).not.toContain("repoStore");
    expect(coreSource).not.toContain("graphStore");
  });

  it("retires MaviHunks.svelte completely", () => {
    expect(existsSync(join(here, "mavi/MaviHunks.svelte"))).toBe(false);
    expect(maviChangesSource).not.toContain("MaviHunks");
  });

  it("renders unified and split modes with toolbar, staging, and read-only gating", () => {
    const editable = render(CoreDiffView, {
      props: {
        diff: SAMPLE_DIFF,
        filePath: "src/auth.ts",
        viewMode: "split",
        showToolbar: true,
        canStage: true,
        canDiscard: true,
        readOnly: false,
        onStageFile: () => {},
        onDiscardFile: () => {},
      },
    });
    expect(editable.body).toContain('data-testid="core-diff-toolbar"');
    expect(editable.body).toContain('data-testid="core-diff-stage-file"');
    expect(editable.body).toContain('data-testid="core-diff-discard-file"');
    expect(editable.body).toContain("Split");
    expect(editable.body).toContain("Unified");

    const readOnly = render(CoreDiffView, {
      props: {
        diff: SAMPLE_DIFF,
        filePath: "src/auth.ts",
        numbered: false,
        readOnly: true,
        showToolbar: true,
        canStage: true,
        canDiscard: true,
      },
    });
    expect(readOnly.body).not.toContain('data-testid="core-diff-stage-file"');
    expect(readOnly.body).not.toContain('data-testid="core-diff-discard-file"');
  });

  it("renders MaviChanges with CoreDiffView, wide toggle, and pinned review comment queue", () => {
    const scopeKey = "mavi:test-thread-core-diff";
    reviewCommentsStore.clearScope(scopeKey);
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 12,
      side: "new",
      snippet: "+  if (token.length < 16) return false;",
      note: "Check constant-time comparison here.",
    });

    const thread: ThreadState = {
      turn: 1,
      items: [
        {
          kind: "tool",
          id: "tool-1",
          turn: 1,
          name: "Edit",
          input: { file_path: "/repo/src/auth.ts" },
          status: "ok",
          result: "ok",
          patch: [
            {
              oldStart: 10,
              oldLines: 3,
              newStart: 10,
              newLines: 4,
              lines: [
                "   if (!token) return false;",
                "-  return token.length > 8;",
                "+  if (token.length < 16) return false;",
                "+  return token.startsWith('gp_');",
                " }",
              ],
            },
          ],
        },
      ],
      turnFiles: {},
      streaming: false,
      error: null,
    };

    try {
      const { body } = render(MaviChanges, {
        props: {
          thread,
          root: "/repo",
          sessionId: "sess-1",
          threadKey: "test-thread-core-diff",
          focus: "src/auth.ts",
          wide: true,
          onToggleWide: () => {},
          onHide: () => {},
        },
      });
      expect(body).toContain('data-testid="mavi-changes-wide-toggle"');
      expect(body).toContain('data-testid="core-diff-toolbar"');
      expect(body).toContain('data-testid="core-diff-file-comments"');
      expect(body).toContain("Check constant-time comparison here.");
      expect(body).toContain('data-testid="mavi-review-queue"');
      expect(body).toContain('data-testid="mavi-review-send"');
      expect(body).toContain("1 review comment across 1 file");
    } finally {
      reviewCommentsStore.clearScope(scopeKey);
    }
  });
});
