import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import { buildUnifiedRangeAnchor, splitUnifiedPatch } from "../../diff/unifiedPatch";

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

  it("renders per-line review comment action, inline edit control, and anchored comment pill in UnifiedPatchView", () => {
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
        onUpdateComment: () => {},
        onRemoveComment: () => {},
      },
    });

    expect(body).toContain('data-testid="unified-line-comment-btn"');
    expect(body).toContain('data-testid="unified-inline-edit-btn"');
    expect(body).toContain("src/auth.ts:11");
    expect(body).toContain("Use typed DomainError here");
  });

  it("anchors multi-line Shift-click ranges with full startLine-endLine and combined diff snippet", () => {
    const [file] = splitUnifiedPatch(SAMPLE_PATCH);
    const anchor = buildUnifiedRangeAnchor(
      file,
      { hunkIdx: 0, lineIdx: 0 },
      { hunkIdx: 0, lineIdx: 2 },
    );
    expect(anchor).not.toBeNull();
    expect(anchor!.filePath).toBe("src/auth.ts");
    expect(anchor!.startLine).toBe(10);
    expect(anchor!.endLine).toBe(12);
    expect(anchor!.snippet).toContain("  const ok = true;");
    expect(anchor!.snippet).toContain("+   if (!ok) throw new Error('bad');");
    expect(anchor!.snippet).toContain("  return ok;");
  });

  it("dispatches anchored PR comments via send_to_agent / Mavi bridge and wires shared ReviewCommentsDrawer", async () => {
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
    expect(terminalRes.includedCount).toBe(1);
    expect(terminalRes.omittedCount).toBe(0);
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
    expect(prSource).toContain("ReviewCommentsDrawer");
    expect(prSource).toContain('sendTestId="pr-send-review-comments"');
    expect(prSource).toContain('maviTestId="pr-send-review-comments-mavi"');
    expect(prSource).toContain("onUpdateComment={updatePrComment}");
  });
});
