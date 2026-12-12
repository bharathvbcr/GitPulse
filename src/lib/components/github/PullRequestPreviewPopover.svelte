<script lang="ts">
  import { MessageSquare, FileDiff } from "@lucide/svelte";
  import type { PullRequestDetail, PullRequestInfo } from "../../github/types";
  import { excerptPrBody, formatCheckCounts, formatMergeability } from "../../github/prPreview";
  import { LAYERS } from "../../ui/layers";

  let {
    pr,
    detail = null,
    loading = false,
    error = null,
  }: {
    pr: PullRequestInfo;
    detail?: PullRequestDetail | null;
    loading?: boolean;
    error?: string | null;
  } = $props();

  const additions = $derived(detail?.additions ?? pr.additions ?? 0);
  const deletions = $derived(detail?.deletions ?? pr.deletions ?? 0);
  const changedFiles = $derived(detail?.changed_files ?? pr.changed_files ?? 0);
  const author = $derived(detail?.author || pr.author || "");
  const labels = $derived(pr.labels ?? []);
  const commentCount = $derived(pr.comment_count ?? 0);
  const checkSummary = $derived(formatCheckCounts(pr));
  const bodyExcerpt = $derived(detail ? excerptPrBody(detail.body) : "");
  const mergeBadge = $derived(detail ? formatMergeability(detail.mergeable, detail.merge_state) : null);
  const reviewLabel = $derived(
    (detail?.review_decision || pr.review_decision || "").toLowerCase().replace(/_/g, " "),
  );
</script>

<div
  role="tooltip"
  data-testid="pr-preview-popover"
  data-pr-preview={pr.number}
  style="z-index: {LAYERS.TOOLTIP}"
  class="gp-card absolute left-3 right-3 top-full mt-1.5 max-w-xl p-3 shadow-lg space-y-2 text-meta"
>
  <div class="flex items-start justify-between gap-2">
    <div class="min-w-0">
      <div class="font-medium text-textPrimary truncate">#{pr.number} {pr.title}</div>
      <div class="mt-0.5 text-micro text-textMuted font-mono flex flex-wrap items-center gap-x-2 gap-y-0.5">
        {#if author}<span>by {author}</span>{/if}
        <span>{pr.head_ref} → {pr.base_ref}</span>
        {#if reviewLabel}<span>{reviewLabel}</span>{/if}
      </div>
    </div>
    {#if mergeBadge}
      <span
        class="gp-chip shrink-0"
        data-testid="pr-preview-mergeability"
        data-tone={mergeBadge.tone}
      >
        {mergeBadge.label}
      </span>
    {:else if loading}
      <span class="gp-chip shrink-0" data-tone="neutral" data-testid="pr-preview-loading-badge">
        Checking mergeability…
      </span>
    {/if}
  </div>

  <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-micro font-mono text-textMuted" data-testid="pr-preview-local-stats">
    <span class="inline-flex items-center gap-1">
      <FileDiff size={12} class="shrink-0" />
      <span class="text-ok">+{additions}</span>
      <span class="text-danger">−{deletions}</span>
      <span>in {changedFiles} {changedFiles === 1 ? "file" : "files"}</span>
    </span>
    <span class="inline-flex items-center gap-1">
      <MessageSquare size={12} class="shrink-0" />
      <span>{commentCount} {commentCount === 1 ? "comment" : "comments"}</span>
    </span>
    {#if checkSummary}
      <span>Checks: {checkSummary}</span>
    {:else if pr.ci_status}
      <span>CI {pr.ci_status}</span>
    {/if}
  </div>

  {#if labels.length > 0}
    <div class="flex flex-wrap gap-1" data-testid="pr-preview-labels">
      {#each labels.slice(0, 4) as label (label)}
        <span class="gp-chip" data-tone="neutral">{label}</span>
      {/each}
      {#if labels.length > 4}
        <span class="gp-chip" data-tone="neutral">+{labels.length - 4}</span>
      {/if}
    </div>
  {/if}

  <div class="rounded-lg bg-background/60 px-2.5 py-2 text-micro leading-relaxed" data-testid="pr-preview-detail">
    {#if detail}
      {#if bodyExcerpt}
        <p class="text-textPrimary/90 font-sans m-0">{bodyExcerpt}</p>
      {:else}
        <p class="text-textMuted italic font-sans m-0">No description provided.</p>
      {/if}
    {:else if loading}
      <div class="space-y-1.5" data-testid="pr-preview-placeholder" aria-busy="true">
        <div class="h-2.5 w-5/6 rounded bg-surfaceMuted/80 animate-pulse"></div>
        <div class="h-2.5 w-2/3 rounded bg-surfaceMuted/80 animate-pulse"></div>
      </div>
    {:else if error}
      <p class="text-textMuted font-sans m-0" data-testid="pr-preview-error">{error}</p>
    {/if}
  </div>
</div>
