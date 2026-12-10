<script lang="ts">
  import { Check, Plus, X } from "@lucide/svelte";
  import {
    findingLocationLabel,
    severityLabel,
    severityTone,
    type PreReviewFinding,
  } from "../diff/preReview";

  interface Props {
    finding: PreReviewFinding;
    promoted?: boolean;
    compact?: boolean;
    onPromote?: (finding: PreReviewFinding) => void;
    onDismiss?: (findingId: string) => void;
  }

  let {
    finding,
    promoted = false,
    compact = false,
    onPromote,
    onDismiss,
  }: Props = $props();

  const accentBorderClass = $derived(
    finding.severity === "critical" || finding.severity === "high"
      ? "border-danger/35"
      : finding.severity === "medium"
        ? "border-accent/35"
        : "border-edge",
  );
</script>

<div
  class="rounded-lg border {accentBorderClass} bg-surface {compact ? 'p-2.5' : 'p-3'} font-sans"
  data-testid="pre-review-finding-card"
  data-severity={finding.severity}
>
  <div class="flex items-start justify-between gap-2">
    <div class="flex flex-wrap items-center gap-1.5 min-w-0">
      <span class="gp-chip" data-tone={severityTone(finding.severity)}>
        {severityLabel(finding.severity)}
      </span>
      {#if finding.category}
        <span class="gp-chip" data-tone="neutral">{finding.category}</span>
      {/if}
      <h4 class="text-xs font-semibold text-textPrimary break-words">{finding.title}</h4>
    </div>
    <span class="shrink-0 font-mono text-micro text-textMuted">
      {findingLocationLabel(finding)}
    </span>
  </div>

  <p class="mt-1.5 text-meta text-textMuted whitespace-pre-wrap break-words leading-relaxed">
    {finding.body}
  </p>

  {#if finding.suggestion}
    <pre class="mt-2 max-h-28 overflow-auto rounded border border-edge bg-background px-2 py-1.5 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.suggestion}</pre>
  {/if}

  <div class="mt-2.5 flex flex-wrap items-center gap-1.5">
    {#if onPromote}
      <button
        type="button"
        class="gp-btn {promoted ? 'border-ok/35 bg-ok/15 text-ok' : ''}"
        data-variant={promoted ? undefined : "primary"}
        data-size="sm"
        disabled={promoted}
        data-testid="pre-review-promote-btn"
        onclick={() => onPromote?.(finding)}
      >
        {#if promoted}
          <Check size={12} />
          <span>Added to queue</span>
        {:else}
          <Plus size={12} />
          <span>Add to review queue</span>
        {/if}
      </button>
    {/if}
    {#if onDismiss}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="pre-review-dismiss-btn"
        onclick={() => onDismiss?.(finding.id)}
      >
        <X size={12} />
        <span>Dismiss</span>
      </button>
    {/if}
  </div>
</div>
