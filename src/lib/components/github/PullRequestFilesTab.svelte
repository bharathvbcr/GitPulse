<script lang="ts">
  import Skeleton from "../Skeleton.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import type { PrReviewVerdict } from "../../github/types";
  import type { UnifiedPatchFile } from "../../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment } from "../../diff/reviewComments";

  let {
    prFiles,
    filesLoaded,
    hasMoreFiles,
    diffLoading,
    loadingMoreFiles,
    diffError,
    maxFilesNotice,
    loadingFilePaths,
    filePatchErrors,
    filePatchNotices,
    prComments,
    sendingComments,
    open,
    busy,
    locked,
    publishOpen = $bindable(false),
    inlineVerdict = $bindable<PrReviewVerdict>("comment"),
    inlineSummary = $bindable(""),
    onRetry,
    onLoadMoreFiles,
    onLoadFilePatch,
    onAddComment,
    onRemoveComment,
    onSendCommentsToAgent,
    onClearComments,
    onPublishInlineReview,
  }: {
    prFiles: UnifiedPatchFile[];
    filesLoaded: boolean;
    hasMoreFiles: boolean;
    diffLoading: boolean;
    loadingMoreFiles: boolean;
    diffError: string | null;
    maxFilesNotice: string | null;
    loadingFilePaths: Set<string>;
    filePatchErrors: Record<string, string>;
    filePatchNotices: Record<string, string>;
    prComments: ReviewComment[];
    sendingComments: boolean;
    open: boolean;
    busy: boolean;
    locked: boolean;
    publishOpen?: boolean;
    inlineVerdict?: PrReviewVerdict;
    inlineSummary?: string;
    onRetry: () => void;
    onLoadMoreFiles: () => void;
    onLoadFilePatch: (filePath: string) => void;
    onAddComment: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment: (id: string) => void;
    onSendCommentsToAgent: (target: "terminal" | "mavi") => void;
    onClearComments: () => void;
    onPublishInlineReview: () => void;
  } = $props();
</script>

{#if diffLoading && !filesLoaded}
  <Skeleton variant="text" count={4} />
{:else if diffError}
  <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
    <span>{diffError}</span>
    <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>Try again</button>
  </div>
{:else if filesLoaded}
  {#if maxFilesNotice}
    <div class="gp-notice text-micro" data-tone="unknown">{maxFilesNotice}</div>
  {/if}
  {#if prComments.length > 0}
    <div class="space-y-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 text-micro" data-testid="pr-review-comments-bar">
      <div class="flex flex-wrap items-center gap-2">
        <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
          {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
        </span>
        {#if open}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={busy || locked}
            data-testid="pr-publish-review-toggle"
            onclick={() => (publishOpen = !publishOpen)}
          >
            {publishOpen ? "Hide publisher" : "Publish to GitHub…"}
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingComments}
          data-testid="pr-send-review-comments"
          onclick={() => onSendCommentsToAgent("terminal")}
        >
          Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingComments}
          data-testid="pr-send-review-comments-mavi"
          onclick={() => onSendCommentsToAgent("mavi")}
        >
          Send to Mavi
        </button>
        <button
          type="button"
          class="gp-btn ml-auto"
          data-variant="ghost"
          data-size="sm"
          onclick={onClearComments}
        >
          Clear
        </button>
      </div>
      {#if publishOpen && open}
        <div class="space-y-1.5 border-t border-accent/25 pt-2" data-testid="pr-publish-review-form">
          <div class="flex flex-wrap items-center gap-2">
            <label class="flex items-center gap-1.5 text-textMuted">
              Verdict
              <select class="gp-select" bind:value={inlineVerdict} disabled={busy || locked}>
                <option value="comment">Comment</option>
                <option value="approve">Approve</option>
                <option value="request_changes">Request changes</option>
              </select>
            </label>
          </div>
          <textarea
            class="gp-field-multi w-full min-h-12 font-sans"
            placeholder="Optional review summary (published together with your inline comments)"
            bind:value={inlineSummary}
            disabled={busy || locked}
          ></textarea>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={busy || locked}
              data-testid="pr-publish-review-submit"
              onclick={onPublishInlineReview}
            >
              Publish review ({prComments.length} inline)…
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}
  <UnifiedPatchView
    files={prFiles}
    hasMoreFiles={hasMoreFiles}
    loadingMoreFiles={loadingMoreFiles}
    onLoadMoreFiles={onLoadMoreFiles}
    onLoadFilePatch={onLoadFilePatch}
    {loadingFilePaths}
    {filePatchErrors}
    {filePatchNotices}
    emptyMessage="No textual file changes in this pull request."
    comments={prComments}
    onAddComment={onAddComment}
    onRemoveComment={onRemoveComment}
  />
{/if}
