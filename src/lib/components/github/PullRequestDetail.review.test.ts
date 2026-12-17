import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import BlastRadiusPanel from "../BlastRadiusPanel.svelte";
import HunkImpactStrip from "../HunkImpactStrip.svelte";
import HunkImpactDrawer from "../HunkImpactDrawer.svelte";
import { composeHunkImpactPayloads } from "../../codeintel/hunkImpact";
import type { CodeintelHunkImpactItem, CodeintelHunkImpactPayload } from "../../codeintel/types";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";

const SAMPLE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -10,2 +10,3 @@ export function check() {",
  "   const ok = true;",
  "+  if (!ok) throw new Error('bad');",
  "   return ok;",
  "}",
].join("\n");

describe("PullRequestDetail & UnifiedPatchView inline review comments", () => {
  beforeEach(() => {
    reviewCommentsStore.clearScope("pr:/repo#42");
  });

  it("renders per-line review comment action and anchored comment pill in UnifiedPatchView", () => {
    reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Use typed DomainError here",
    });

    const { body } = render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        comments: reviewCommentsStore.forScope("pr:/repo#42"),
        onAddComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and exposes PR actions", async () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 12,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Wrap with typed AuthError",
    });
    if (!c1) throw new Error("Expected ReviewComment to be created");

    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const terminalRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "terminal", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(terminalRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledTimes(1);
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("src/auth.ts:11-12");
    expect(sendToTerminal.mock.calls[0]?.[0]).toContain("Wrap with typed AuthError");

    const maviRes = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "mavi", checkout: "/repo", label: "PR #42", prNumber: 42 },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledTimes(1);

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('data-testid="pr-send-review-comments"');
    expect(prSource).toContain('data-testid="pr-send-review-comments-mavi"');
    expect(prSource).toContain("Send {prComments.length} review comment");
    expect(prSource).toContain("getHunkImpact");
    expect(prSource).toContain("diffTruncated: currentDiff.truncated");
    expect(prSource).toContain("skippedFiles: currentDiff.skipped_files");
    expect(prSource).toContain("patchBasisUnverified");
    expect(prSource).toContain("head_oid_verified");
    expect(prSource).toContain("<BlastRadiusPanel");
    expect(prSource).toContain("{#snippet hunkExtras");
    expect(prSource).toContain("{#snippet hunkDrawer");
  });

  it("renders basis_mismatch file-level estimates instead of >= lower bounds and surfaces forge truncation in PR BlastRadiusPanel", () => {
    const fallbackItem: CodeintelHunkImpactItem = {
      file_path: "src/auth.ts",
      start_line: 10,
      end_line: 16,
      complete: false,
      basis_mode: "file_fallback",
      seeds: [],
      direct_callers: 3,
      impacted_count: 4,
      impacted: [
        { qualified_name: "src/api.ts::handleLogin", file_path: "src/api.ts", distance: 1 },
      ],
      affected_tests: [{ path: "src/auth.test.ts", distance: 1 }],
      test_signal: "changed",
      modules: [],
      unattributed: [
        {
          path: "src/auth.ts",
          start_line: 10,
          end_line: 16,
          reason_kind: "basis_mismatch",
          reason: "Index built at 8f3a1c2 while PR head is deadbeef",
        },
      ],
      refusals: [],
    };
    const payload: CodeintelHunkImpactPayload = {
      response: {
        source_freshness: { fresh: true },
        available: true,
        reason: null,
        items: [fallbackItem],
        total: 1,
        shown: 1,
        truncated: false,
      },
      complete: false,
      hunks: [fallbackItem],
      impacted: [],
      affected_tests: fallbackItem.affected_tests,
      modules: [],
      unattributed: fallbackItem.unattributed,
      scope: {
        indexed_head: "8f3a1c2",
        change: "1 hunk(s)",
        changed_files_count: 1,
        seed_count: 0,
        unattributed_count: 1,
        refusals: ["basis_mismatch: index at 8f3a1c2 vs head deadbeef"],
      },
    };

    const composed = composeHunkImpactPayloads([payload], ["src/auth.ts"], {
      diffTruncated: true,
      skippedFiles: 2,
      patchBasisUnverified: true,
    });
    expect(composed.total_impacted).toBe(0);
    expect(composed.layers_truncated).toBe(true);
    expect(composed.file_fallback_hunks).toBe(1);

    const panelBody = render(BlastRadiusPanel, {
      props: { blast: composed, title: "Blast radius · PR #42", open: true },
    }).body;
    expect(panelBody).toContain('data-testid="blast-forge-truncated-banner"');
    expect(panelBody).toContain("Patch truncated by forge (2 files omitted)");
    expect(panelBody).toContain("+1 file-level estimate at indexed HEAD");

    const stripBody = render(HunkImpactStrip, { props: { item: fallbackItem } }).body;
    expect(stripBody).toContain("Unattributed: basis mismatch");
    expect(stripBody).toContain("file-level estimate · 4 impacted");
    expect(stripBody).not.toContain("≥4");

    const drawerBody = render(HunkImpactDrawer, {
      props: { item: fallbackItem, expanded: true },
    }).body;
    expect(drawerBody).toContain("File-level estimate at indexed HEAD");
    expect(drawerBody).not.toContain(">lower bound<");
  });
});
