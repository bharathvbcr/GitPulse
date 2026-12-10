import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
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
  });

  it("tracks activeAction per PR action, derives busy for onBusyChange, and renders spinners with active labels", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

    expect(prSource).toContain('import { Loader } from "@lucide/svelte";');
    expect(prSource).toContain(
      'type PrActiveAction = "worktree" | "checkout" | "approve" | "comment" | "request_changes" | "merge";',
    );
    expect(prSource).toContain("let activeAction = $state<PrActiveAction | null>(null);");
    expect(prSource).toContain("const busy = $derived(activeAction !== null);");
    expect(prSource).toContain("onBusyChange?.(busy);");

    // Cancelled confirmation returns null; finally must still clear activeAction.
    const runFn = prSource.slice(
      prSource.indexOf("async function run("),
      prSource.indexOf("async function checkoutInPlace()"),
    );
    expect(runFn).toContain("if (!result) return;");
    expect(runFn).toContain("finally {");
    expect(runFn).toContain("activeAction = null;");

    for (const [action, label] of [
      ["worktree", "Opening worktree…"],
      ["checkout", "Checking out…"],
      ["approve", "Approving…"],
      ["comment", "Commenting…"],
      ["request_changes", "Requesting changes…"],
      ["merge", "Merging…"],
    ] as const) {
      expect(prSource).toContain(`aria-busy={activeAction === "${action}"}`);
      expect(prSource).toContain(`{#if activeAction === "${action}"}`);
      expect(prSource).toContain(label);
    }
    expect(prSource).toContain('<Loader size={12} class="animate-spin" />');
  });

  it("tracks sendingTarget and reports failed review comment dispatches without duplicating terminal toasts", async () => {
    const c1 = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "if (!ok) throw new Error('bad');",
      note: "Check error handling",
    });
    if (!c1) throw new Error("Expected ReviewComment to be created");

    const failedTerminal = await dispatchReviewCommentsToAgent(
      [c1],
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal: vi.fn().mockResolvedValue(false), sendToMavi: vi.fn() },
    );
    expect(failedTerminal.sent).toBe(false);
    expect(failedTerminal.text.length).toBeGreaterThan(0);

    const emptyDispatch = await dispatchReviewCommentsToAgent(
      [],
      { target: "terminal", checkout: "/repo", prNumber: 42 },
      { sendToTerminal: vi.fn().mockResolvedValue(true), sendToMavi: vi.fn() },
    );
    expect(emptyDispatch).toEqual({ sent: false, text: "" });

    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('let sendingTarget = $state<"terminal" | "mavi" | null>(null);');
    expect(prSource).toContain("const sendingComments = $derived(sendingTarget !== null);");
    expect(prSource).toContain('aria-busy={sendingTarget === "terminal"}');
    expect(prSource).toContain('aria-busy={sendingTarget === "mavi"}');
    expect(prSource).toContain("Sending…");
    expect(prSource).toContain("Opening Mavi…");

    const sendFn = prSource.slice(
      prSource.indexOf("async function sendPrCommentsToAgent("),
      prSource.indexOf("async function loadDiff("),
    );
    expect(sendFn).toContain("if (res.sent) {");
    expect(sendFn).toContain("} else {");
    expect(sendFn).toContain("actionError = message;");
    expect(sendFn).toContain("if (!res.text) {");
    expect(sendFn).toContain("toastStore.error(message);");
    expect(sendFn).toContain("} catch (error) {");
    expect(sendFn).toContain("sendingTarget = null;");
  });
});
