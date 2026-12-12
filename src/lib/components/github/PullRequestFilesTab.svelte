<script lang="ts">
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import type { PullRequestDetail, PullRequestDiff } from "../../github/types";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";

  let {
    repoPath,
    number,
    detail,
  }: {
    repoPath: string;
    number: number;
    detail: PullRequestDetail;
  } = $props();

  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail.head_oid}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (prComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        prComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${prComments.length} review comment${prComments.length === 1 ? "" : "s"}.`
            : `Sent ${prComments.length} review comment${prComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  async function loadDiff(force = false) {
    const key = `${repoPath}:${number}:${detail.head_oid}`;
    if (!force && loadedDiffKey === key && diff !== null) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
      if (guard.isLive()) {
        diff = next;
        loadedDiffKey = `${repoPath}:${number}:${detail.head_oid}`;
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  $effect(() => {
    void `${repoPath}:${number}:${detail.head_oid}`;
    void loadDiff();
    return () => {
      diffGuard?.cancel();
    };
  });
</script>

{#if diffLoading && !diff}
  <Skeleton variant="text" count={4} />
{:else if diffError}
  <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
    <span>{diffError}</span>
    <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
  </div>
{:else if diff}
  {#if prComments.length > 0}
    <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
      <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
        {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
      </span>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pr-send-review-comments"
        onclick={() => void sendPrCommentsToAgent("terminal")}
      >
        Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pr-send-review-comments-mavi"
        onclick={() => void sendPrCommentsToAgent("mavi")}
      >
        Send to Mavi
      </button>
      <button
        type="button"
        class="gp-btn ml-auto"
        data-variant="ghost"
        data-size="sm"
        onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
      >
        Clear
      </button>
    </div>
  {/if}
  <UnifiedPatchView
    patch={diff.patch}
    truncated={diff.truncated}
    totalBytes={diff.total_bytes}
    emptyMessage="No textual file changes in this pull request."
    comments={prComments}
    onAddComment={addPrComment}
    onRemoveComment={removePrComment}
  />
{/if}
