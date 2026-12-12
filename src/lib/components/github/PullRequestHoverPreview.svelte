<script lang="ts">
  import { FileDiff, MessageSquareText, CheckCircle2, XCircle, Clock, ChevronRight } from "@lucide/svelte";
  import type { PullRequestDetail, PullRequestInfo } from "../../github/types";
  import {
    extractPrPreviewExcerpt,
    formatMergeReadiness,
    summarizePrChecks,
  } from "../../github/prPreview";
  import MarkdownBody from "../MarkdownBody.svelte";

  interface Props {
    pr: PullRequestInfo;
    detail: PullRequestDetail | null;
    loading: boolean;
    error: string | null;
    onOpenDetails: () => void;
    onClose: () => void;
  }

  let { pr, detail, loading, error, onOpenDetails, onClose }: Props = $props();

  let excerpt = $derived(detail ? extractPrPreviewExcerpt(detail.body) : { text: "", truncated: false });
  let checkSummary = $derived(detail ? summarizePrChecks(detail.checks) : null);
  let readiness = $derived(detail ? formatMergeReadiness(detail) : null);
</script>

<div
  class="mt-2.5 pt-2.5 border-t border-edge/70 rounded-b-xl bg-surfaceElevated/60 -mx-3.5 -mb-3.5 px-3.5 pb-3 space-y-2"
  role="region"
  aria-label={`Inline preview for pull request #${pr.number}`}
  data-testid="pr-hover-preview"
>
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2 text-micro font-mono text-textMuted flex-wrap">
      {#if detail}
        <span class="text-textSecondary font-medium">@{detail.author || "unknown"}</span>
        <span class="inline-flex items-center gap-1" title="Diff statistics">
          <FileDiff size={12} class="text-textMuted" />
          <span class="text-ok">+{detail.additions}</span>
          <span class="text-bad">−{detail.deletions}</span>
          <span>in {detail.changed_files} {detail.changed_files === 1 ? "file" : "files"}</span>
        </span>
        {#if readiness}
          <span class="gp-chip" data-tone={readiness.tone}>{readiness.label}</span>
        {/if}
        {#if checkSummary && checkSummary.total > 0}
          <span class="inline-flex items-center gap-1">
            {#if checkSummary.failed > 0}
              <XCircle size={12} class="text-bad" />
              <span class="text-bad">{checkSummary.failed}/{checkSummary.total} failed</span>
            {:else if checkSummary.running > 0}
              <Clock size={12} class="text-warn" />
              <span class="text-warn">{checkSummary.running} running · {checkSummary.passed}/{checkSummary.total} passed</span>
            {:else}
              <CheckCircle2 size={12} class="text-ok" />
              <span class="text-ok">{checkSummary.passed}/{checkSummary.total} checks passed</span>
            {/if}
          </span>
        {/if}
      {:else if loading}
        <span class="animate-pulse text-textMuted">Loading PR preview…</span>
      {:else}
        <span>{pr.head_ref} → {pr.base_ref}</span>
        {#if pr.review_decision}
          <span>· {pr.review_decision.toLowerCase().replaceAll("_", " ")}</span>
        {/if}
      {/if}
    </div>
    <div class="flex items-center gap-1 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        onclick={onOpenDetails}
        data-testid="pr-hover-preview-expand"
      >
        <span>Open details</span>
        <ChevronRight size={12} />
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        onclick={onClose}
        aria-label={`Dismiss preview for pull request #${pr.number}`}
      >
        Dismiss
      </button>
    </div>
  </div>

  {#if error}
    <div class="text-micro text-textMuted" role="status">
      Preview unavailable: {error}
    </div>
  {:else if detail}
    {#if excerpt.text}
      <div class="rounded-lg bg-surface/80 border border-edge/60 px-2.5 py-2 max-h-36 overflow-y-auto">
        <MarkdownBody
          source={excerpt.text}
          class="text-micro text-textSecondary leading-relaxed break-words"
        />
      </div>
    {:else}
      <div class="flex items-center gap-1.5 text-micro text-textMuted italic">
        <MessageSquareText size={12} />
        <span>No description provided.</span>
      </div>
    {/if}
  {:else if loading}
    <div class="space-y-1.5 py-1" aria-hidden="true">
      <div class="h-2.5 w-3/4 rounded bg-edge/50 animate-pulse"></div>
      <div class="h-2.5 w-1/2 rounded bg-edge/40 animate-pulse"></div>
    </div>
  {/if}
</div>
