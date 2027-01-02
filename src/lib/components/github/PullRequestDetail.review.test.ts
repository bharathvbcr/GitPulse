// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "../UnifiedPatchView.svelte";
import PullRequestDiffViewer from "./PullRequestDiffViewer.svelte";
import { unhighlight } from "../../__tests__/unhighlight";
import { dispatchReviewCommentsToAgent, reviewCommentsStore } from "../../diff/reviewComments";
import { viewedFilesStore } from "../../diff/viewedFiles";
import { mapReviewCommentsToGitHub } from "../../github/prActions";
import { createViewedSync, type ViewedFiles } from "../../github/prViewedSync";
import type { PullRequestReviewThread } from "../../github/types";
import { composerDraftStore, prReplyDraftKey } from "../../stores/composerDraftStore";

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

  it("dispatches anchored PR comments via send_to_agent / Manvi bridge and exposes PR actions", async () => {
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
    expect(prSource).toContain('data-testid="pr-open-github-review"');
    expect(prSource).toContain('data-testid="pr-files-review-form"');
    expect(prSource).toContain('data-testid="pr-submit-batched-review"');
    expect(prSource).toContain('data-testid="pr-overview-inline-notice"');
  });

  it("uses neutral review comment placeholder in UnifiedPatchView and maps inline comments for GitHub", () => {
    const patchViewSource = readFileSync(new URL("../UnifiedPatchView.svelte", import.meta.url), "utf8");
    expect(patchViewSource).toContain('placeholder="Write a review comment…"');
    expect(patchViewSource).not.toContain("Write review note for the agent");

    const oldComment = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 9,
      endLine: 9,
      side: "old",
      note: "Keep fallback error",
    });
    const rangeComment = reviewCommentsStore.add({
      scopeKey: "pr:/repo#42",
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 13,
      side: "ctx",
      note: "Clarify branch condition",
    });
    expect(oldComment).not.toBeNull();
    expect(rangeComment).not.toBeNull();

    const mapped = mapReviewCommentsToGitHub(reviewCommentsStore.forScope("pr:/repo#42"));
    expect(mapped).toEqual([
      { path: "src/auth.ts", line: 9, side: "left", body: "Keep fallback error" },
      {
        path: "src/auth.ts",
        start_line: 11,
        start_side: "right",
        line: 13,
        side: "right",
        body: "Clarify branch condition",
      },
    ]);
  });

  it("preserves local comments on failure or cancel and clears them only after review submission succeeds", async () => {
    const scopeKey = "pr:/repo#42";
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/auth.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      note: "Use typed DomainError here",
    });

    const submit = async (outcome: "cancel" | "error" | "ok") => {
      const comments = mapReviewCommentsToGitHub(reviewCommentsStore.forScope(scopeKey));
      expect(comments).toHaveLength(1);
      if (outcome === "cancel") return null;
      if (outcome === "error") throw new Error("HTTP 422 Unprocessable Entity: commit_id is not part of the pull request");
      reviewCommentsStore.clearScope(scopeKey);
      return { output: "https://github.com/acme/repo/pull/42#pullrequestreview-1" };
    };

    // Cancel preserves comments.
    expect(await submit("cancel")).toBeNull();
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(1);

    // 422 failure preserves comments.
    await expect(submit("error")).rejects.toThrow("422");
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(1);

    // Success clears comments.
    const ok = await submit("ok");
    expect(ok?.output).toContain("pullrequestreview-1");
    expect(reviewCommentsStore.forScope(scopeKey)).toHaveLength(0);
  });

  it("sends the commit on screen with every approval, inline comments or not", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const review = source.slice(source.indexOf("function review("), source.indexOf("async function merge("));
    expect(review).toContain('(attachInline || verdict === "approve") && detail?.head_oid ? { commit_id: detail.head_oid } : {}');
    expect(review).toContain("...pinned,");
  });

  it("marks no file viewed from a commit range, which shows only part of its change", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(source).toContain("onToggleViewed={rangeFiles || !isGitHub ? undefined : ");
  });

  it("drops a posted comment's draft itself, for the pull request it was sent to", () => {
    // A row closed mid-post has no draft effect left to do it.
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const run = source.slice(source.indexOf("async function run("));
    const captured = run.indexOf("const commentKeyAtSubmit = commentDraftKey;");
    const posted = run.indexOf("await confirmAndRunPrAction(");
    const dropped = run.indexOf("composerDraftStore.delete(commentKeyAtSubmit);");
    expect(captured).toBeGreaterThan(-1);
    expect(posted).toBeGreaterThan(captured);
    expect(dropped).toBeGreaterThan(posted);
    expect(run).toContain('if (commentDraftKey === commentKeyAtSubmit) commentBody = "";');
  });
});

describe("GitHub review threads on the diff", () => {
  const thread = (over: Partial<PullRequestReviewThread> & { id: string }, body: string): PullRequestReviewThread => ({
    path: "src/auth.ts",
    line: 11,
    original_line: 11,
    start_line: null,
    diff_side: "RIGHT",
    is_resolved: false,
    is_outdated: false,
    resolved_by: "",
    diff_hunk: "",
    comments_truncated: false,
    comments: [
      {
        id: `${over.id}-c`,
        author: "alice",
        body,
        body_truncated: false,
        path: "src/auth.ts",
        line: 11,
        created_at: "2026-01-02T03:04:05Z",
        url: "https://github.com/acme/repo/pull/42#discussion_r1",
      },
    ],
    ...over,
  });
  const show = (reviewThreads: PullRequestReviewThread[], extra: Record<string, unknown> = {}) =>
    unhighlight(render(UnifiedPatchView, {
      props: {
        patch: SAMPLE_PATCH,
        reviewThreads,
        onReplyThread: async () => true,
        onResolveThread: async () => true,
        ...extra,
      },
    }).body);

  it("draws an open thread under its line, with reply and resolve", () => {
    const body = show([thread({ id: "PRRT_1" }, "Return a typed error.")]);
    expect(body).not.toContain('data-testid="unified-unplaced-threads"');
    expect(body.indexOf("Return a typed error.")).toBeGreaterThan(body.indexOf("throw new Error"));
    expect(body.indexOf("Return a typed error.")).toBeLessThan(body.indexOf("return ok;"));
    expect(body).toContain('data-testid="review-thread-reply-open"');
    expect(body).toContain('data-testid="review-thread-resolve"');
    expect(body).toMatch(/data-testid="unified-file-thread-count"[^>]*>\s*1 thread/);
  });

  it("folds a resolved thread to one line that can be reopened", () => {
    const body = show([thread({ id: "PRRT_1", is_resolved: true }, "Rename this.")]);
    expect(body).toContain("Resolved");
    expect(body).toContain("alice: Rename this.");
    expect(body).toContain("Unresolve…");
    expect(body).not.toContain('data-testid="review-thread-reply-open"');
  });

  it("matches the side of the diff, so a line number on the other side is not mistaken for it", () => {
    // Line 11 is an added line on the right; on the left it is the context line "return ok;".
    const body = show([thread({ id: "PRRT_1", diff_side: "LEFT" }, "About the old line.")]);
    expect(body).not.toContain('data-testid="unified-unplaced-threads"');
    expect(body.indexOf("About the old line.")).toBeGreaterThan(body.indexOf("return ok;"));
  });

  it("lists every thread it cannot draw on a line above the files, with where it was", () => {
    const body = show([
      thread({ id: "PRRT_1", line: null, original_line: 88, is_outdated: true }, "Outdated one."),
      thread({ id: "PRRT_2", line: 900 }, "Past the diff."),
      thread({ id: "PRRT_3", path: "src/cut.ts", is_resolved: true }, "In a file cut from the diff."),
      thread({ id: "PRRT_4", line: null, original_line: null }, "On the whole file."),
    ]);
    expect(body).toContain("4 review threads not on a line shown below (3 unresolved)");
    for (const text of ["src/auth.ts:88", "src/auth.ts:900", "src/cut.ts:11", "On the whole file."]) {
      expect(body).toContain(text);
    }
    expect(body).not.toContain('data-testid="unified-file-thread-count"');
  });

  it("lists a thread past the lines drawn so far above the files", () => {
    const long = ["diff --git a/src/auth.ts b/src/auth.ts", "--- a/src/auth.ts", "+++ b/src/auth.ts", "@@ -0,0 +1,450 @@",
      ...Array.from({ length: 450 }, (_, i) => `+line ${i + 1}`)].join("\n");
    const body = show([thread({ id: "PRRT_1", line: 400 }, "Drawn."), thread({ id: "PRRT_2", line: 401 }, "Further down.")], { patch: long });
    expect(body).toContain("1 review thread not on a line shown below (1 unresolved)");
    expect(body.indexOf("Further down.")).toBeLessThan(body.indexOf("line 1<"));
    expect(body.indexOf("Drawn.")).toBeGreaterThan(body.indexOf("line 400<"));
  });

  it("reads the threads again after a review whose inline comments became threads", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const run = source.slice(source.indexOf("async function run("), source.indexOf("async function checkoutInPlace("));
    expect(run).toContain("if (submittedInline && threads !== null) void loadThreads(true);");
  });

  it("still lists threads when the diff itself has no files", () => {
    expect(show([thread({ id: "PRRT_1" }, "Kept.")], { patch: "" })).toContain("Kept.");
  });

  it("offers an unsent reply again", () => {
    const key = prReplyDraftKey("/repo", 42, "PRRT_1");
    composerDraftStore.set(key, { kind: "pr-reply", body: "Half-written" });
    const body = show([thread({ id: "PRRT_1" }, "Why?")], {
      threadDraftKey: (id: string) => prReplyDraftKey("/repo", 42, id),
    });
    composerDraftStore.delete(key);
    expect(body).toContain('data-testid="review-thread-reply-form"');
    expect(body).toContain("Half-written");
  });

  it("sends thread actions only through the confirming path", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const action = source.slice(source.indexOf("async function runThreadAction("), source.indexOf("function replyToThread("));
    expect(action).toContain("await confirmAndRunPrAction(repoPath, action, detail.repository, { pr: detail })");
    expect(action).toContain("if (busy || locked || !detail) return false;");
    expect(action.indexOf("if (!result) return false;")).toBeLessThan(action.indexOf("onChanged("));
  });
});

describe("review threads sent to an agent", () => {
  it("name the commit they were read at, not one that arrived since", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(source).toContain("reviewThreadPrompt({ number, head_oid: threadsHead }, slug, thread)");
    expect(source).toContain("headOid: threadsHead }, threads.threads, threads.truncated)");
    expect(source).toContain("const threadsHead = $derived(threads?.head_oid ?? \"\");");
  });

  it("put the same commit on a task made from them", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(source).toContain('headOid: subject.kind === "threads" ? threadsHead : detail.head_oid');
    // A file path in the conversation is spelled out as the thread card spells it.
    expect(source).toContain("{visiblePath(rc.path)}");
  });

  it("renders Overview, Conversation, and Files tabs with zero labsUnlocked gates and interactive Conversation threads", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(source).not.toContain("labsUnlocked");
    expect(source).toContain('const TABS: readonly PullRequestTab[] = ["overview", "conversation", "files"]');
    expect(source).toContain('data-testid="pr-conversation-threads"');
    expect(source).toContain("onApplySuggestion={applySuggestion}");
  });

  it("keeps threads past the 2,000-line rendered cap in unified-unplaced-threads", () => {
    const huge = [
      "diff --git a/src/auth.ts b/src/auth.ts",
      "--- a/src/auth.ts",
      "+++ b/src/auth.ts",
      "@@ -0,0 +1,2050 @@",
      ...Array.from({ length: 2050 }, (_, i) => `+const row_${i + 1} = ${i + 1};`),
    ].join("\n");
    const body = unhighlight(
      render(UnifiedPatchView, {
        props: {
          patch: huge,
          reviewThreads: [
            {
              id: "PRRT_DEEP",
              path: "src/auth.ts",
              line: 2025,
              original_line: 2025,
              start_line: null,
              diff_side: "RIGHT",
              is_resolved: false,
              is_outdated: false,
              resolved_by: "",
              diff_hunk: "",
              comments_truncated: false,
              comments: [
                {
                  id: "c-deep",
                  author: "alice",
                  body: "Deep line comment past 2000.",
                  body_truncated: false,
                  path: "src/auth.ts",
                  line: 2025,
                  created_at: "2026-01-02T03:04:05Z",
                  url: "https://github.com/acme/repo/pull/42#discussion_r2025",
                },
              ],
            },
          ],
          onReplyThread: async () => true,
          onResolveThread: async () => true,
        },
      }).body,
    );
    expect(body).toContain('data-testid="unified-unplaced-threads"');
    expect(body).toContain("Deep line comment past 2000.");
    expect(body).toContain("src/auth.ts:2025");
  });
});

describe("PullRequestDiffViewer shared DiffViewer parity", () => {
  const buildLargeTsPatch = (lineCount: number) =>
    [
      "diff --git a/src/large_review.ts b/src/large_review.ts",
      "index 0000000..aaaa111 100644",
      "--- /dev/null",
      "+++ b/src/large_review.ts",
      `@@ -0,0 +1,${lineCount} @@`,
      ...Array.from({ length: lineCount }, (_, i) => `+export const item_${i + 1}: number = ${i + 1};`),
    ].join("\n");

  it("renders a 2,500-line remote PR file in split mode with syntax tokens and line 2,400 reachability", () => {
    const patch = buildLargeTsPatch(2500);
    // Scroll to row 2400 (ROW_HEIGHT = 20px) so VirtualList windows around line 2,400.
    const { body } = render(PullRequestDiffViewer, {
      props: {
        patch,
        initialViewMode: "split",
        initialScrollTop: 2400 * 20,
        onAddComment: () => {},
        onLoadFileContent: async () => null,
        onToggleViewed: () => {},
        commits: [
          {
            sha: "1111111222222233333334444444555555566666",
            short_sha: "1111111",
            message_subject: "feat: large refactor",
            author_name: "Alice",
            author_login: "alice",
            authored_at: "2026-01-01T00:00:00Z",
            parents: ["0000000111111122222223333333444444455555"],
          },
        ],
        onSelectRange: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-diff-split-viewport"');
    expect(body).toContain('data-testid="pr-diff-split-row"');
    expect(body).toContain('data-testid="pr-diff-commit-filter"');
    expect(body).toContain('data-testid="pr-diff-toggle-syntax"');
    expect(body).toContain('data-testid="pr-diff-toggle-wrap"');
    // Line 2,400 is reachable past the legacy 2,000-line cap in UnifiedPatchView.
    expect(body).toContain('data-line-new="2400"');
    expect(unhighlight(body)).toContain("item_2400");
    // Syntax highlighting token classes are emitted on TypeScript keywords/types/numbers.
    expect(body).toContain('<span class="text-syntax-keyword font-medium">export</span>');
    expect(body).toContain('<span class="text-syntax-type">number</span>');
    expect(body).toContain('<span class="text-syntax-number">2400</span>');
  });

  it("offers a suggestion on every review thread it shows, and range selection in both layouts", () => {
    const viewer = readFileSync(new URL("./PullRequestDiffViewer.svelte", import.meta.url), "utf8");
    const cards = viewer.split("<ReviewThreadCard").slice(1).map((rest) => rest.slice(0, rest.indexOf("/>")));
    expect(cards).toHaveLength(2);
    for (const card of cards) expect(card).toContain("{onApplySuggestion}");
    // One unified row and the two columns of a split row.
    expect(viewer.match(/onpointerdown=/g)).toHaveLength(3);
    expect(viewer.match(/onpointerenter=/g)).toHaveLength(3);
  });

  it("takes no new comment while an older commit range is shown", () => {
    const detail = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    // GitHub reads a comment's line against the head, which a range need not show.
    expect(detail).toContain('onAddComment={patchHead === "other" || diffLoading || rangeFiles || !effectiveCapabilities.inline_threads ? undefined : addPrComment}');
  });

  it("says a cut commit range is cut, not how large the pull request is", () => {
    const detail = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(detail).toContain("totalBytes={rangeFiles ? undefined : diff?.total_bytes}");
    const { body } = render(PullRequestDiffViewer, {
      props: { patch: SAMPLE_PATCH, truncated: true, totalBytes: undefined, activeRange: { mode: "commit", headSha: "a".repeat(40) } },
    });
    expect(body).toContain("GitHub lists only the first files of this range.");
  });

  it("goes back to the whole pull request when a commit range cannot be compared", () => {
    const detail = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const select = detail.slice(detail.indexOf("async function selectCommitRange("), detail.indexOf("async function loadPrFileContent("));
    const failed = select.slice(select.indexOf("} catch (error) {"), select.indexOf("} finally {"));
    expect(failed).toContain('activeRange = { mode: "all" };');
    expect(failed).toContain("rangeError = failure(");
  });

  it("looks for viewed marks kept under the head commit before it reads the scope", () => {
    const detail = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const load = detail.slice(detail.indexOf("function loadViewed("), detail.indexOf("async function loadCommits("));
    const adopted = load.indexOf("viewedFilesStore.adoptScope(scope, `${scope}:${detail.head_oid}`)");
    expect(adopted).toBeGreaterThan(-1);
    expect(load.indexOf("createViewedSync(")).toBeGreaterThan(adopted);
  });

  it("invalidates locally persisted viewed state when a file's blob SHA changes on a new commit", async () => {
    const scope = "pr:/repo:42";
    viewedFilesStore.clearScope(scope);
    let latest: ViewedFiles | null = null;

    const sync = createViewedSync({
      read: async () => {
        throw new Error("offline");
      },
      write: async () => "",
      local: {
        paths: () => viewedFilesStore.getSet(scope),
        stale: () => viewedFilesStore.getStaleSet(scope),
        set: (path, viewed, id) => void viewedFilesStore.setViewed(scope, path, viewed, id ?? ""),
        reconcile: (ids) => viewedFilesStore.reconcile(scope, ids),
      },
      onChange: (next) => {
        latest = next;
      },
    });

    await sync.load();
    sync.toggle("src/auth.ts", true, "sha-v1-1111111");
    sync.toggle("src/stable.ts", true, "sha-stable-2222222");
    expect((latest as ViewedFiles | null)?.viewed.has("src/auth.ts")).toBe(true);
    expect((latest as ViewedFiles | null)?.viewed.has("src/stable.ts")).toBe(true);

    // New commit changes src/auth.ts blob SHA while src/stable.ts keeps the same SHA.
    sync.reconcile(
      new Map([
        ["src/auth.ts", "sha-v2-9999999"],
        ["src/stable.ts", "sha-stable-2222222"],
      ]),
    );

    const after = latest as ViewedFiles | null;
    expect(after?.viewed.has("src/auth.ts")).toBe(false);
    expect(after?.changed.has("src/auth.ts")).toBe(true);
    expect(after?.viewed.has("src/stable.ts")).toBe(true);
    expect(after?.changed.has("src/stable.ts")).toBe(false);

    viewedFilesStore.clearScope(scope);
  });
});
