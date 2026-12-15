<script lang="ts">
  import { tick } from "svelte";
  import {
    CheckCircle2,
    ExternalLink,
    HelpCircle,
    LoaderCircle,
    MessageSquare,
    XCircle,
  } from "@lucide/svelte";
  import { placeTooltipBubble } from "../../dom/tipPlace";
  import { LAYERS } from "../../ui/layers";
  import type { PullRequestInfo } from "../../github/types";
  import {
    checkToneClass,
    formatCheckConclusion,
    formatReviewDecision,
    MAX_POPOVER_CHECKS,
    partitionPopoverChecks,
    safeCheckUrl,
    summarizePrChecks,
  } from "../../github/prChecks";

  /**
   * Zero-IPC hover and focus preview popover for an open pull request row.
   *
   * Populated strictly from the already-loaded `PullRequestInfo` record so
   * hovering across a 50-PR queue never triggers `gh pr view` calls. Clamped
   * inside the viewport with `placeTooltipBubble` and capped at 8 check rows.
   */
  let {
    pr,
    anchor,
    onOpenUrl,
    onPointerEnter,
    onPointerLeave,
    onFocusIn,
    onFocusOut,
    onDismiss,
  }: {
    pr: PullRequestInfo | null;
    anchor: HTMLElement | null;
    onOpenUrl: (url: string) => void;
    onPointerEnter: () => void;
    onPointerLeave: () => void;
    onFocusIn: () => void;
    onFocusOut: (event: FocusEvent) => void;
    onDismiss: () => void;
  } = $props();

  let bubble: HTMLDivElement | undefined = $state();
  let left = $state(0);
  let top = $state(0);
  let placed = $state(false);

  const summary = $derived(pr ? summarizePrChecks(pr.checks, pr.ci_status) : null);
  const checkSlice = $derived(pr ? partitionPopoverChecks(pr.checks, MAX_POPOVER_CHECKS) : null);
  const reviewLabel = $derived(pr ? formatReviewDecision(pr.review_decision) : "");
  const hasDiffStats = $derived(
    pr !== null &&
      (pr.additions !== undefined || pr.deletions !== undefined || pr.changed_files !== undefined),
  );

  function reposition() {
    if (!anchor || !bubble || !anchor.isConnected) {
      onDismiss();
      return;
    }
    const rect = anchor.getBoundingClientRect();
    const box = bubble.getBoundingClientRect();
    const next = placeTooltipBubble(
      { left: rect.left, top: rect.top, width: rect.width, height: rect.height },
      { width: box.width, height: box.height },
      { width: window.innerWidth, height: window.innerHeight },
      "below",
    );
    left = next.left;
    top = next.top;
    placed = true;
  }

  $effect(() => {
    if (!pr || !anchor) {
      placed = false;
      return;
    }
    placed = false;
    void tick().then(reposition);
  });

  function onKeyDown(event: KeyboardEvent) {
    if (event.key === "Escape" && pr) {
      event.stopPropagation();
      onDismiss();
    }
  }

  function onScrollCapture(event: Event) {
    if (!pr) return;
    if (bubble && event.target instanceof Node && bubble.contains(event.target)) return;
    onDismiss();
  }

  $effect(() => {
    if (!pr) return;
    window.addEventListener("scroll", onScrollCapture, true);
    return () => {
      window.removeEventListener("scroll", onScrollCapture, true);
    };
  });
</script>

<svelte:window onkeydown={onKeyDown} />

{#if pr && anchor && summary && checkSlice}
  <div
    bind:this={bubble}
    role="dialog"
    tabindex="-1"
    aria-label="Pull request #{pr.number} checks preview"
    data-pr-hover-popover={pr.number}
    class="gp-pop fixed w-88 max-w-[calc(100vw-16px)] rounded-xl border border-edgeStrong bg-surface p-3 text-meta text-textPrimary shadow-pop space-y-2.5 {placed
      ? 'opacity-100'
      : 'opacity-0'}"
    style="left: {left}px; top: {top}px; z-index: {LAYERS.TOOLTIP}"
    onmouseenter={onPointerEnter}
    onmouseleave={onPointerLeave}
    onfocusin={onFocusIn}
    onfocusout={onFocusOut}
  >
    <div class="space-y-1">
      <div class="font-medium text-textPrimary truncate">#{pr.number} {pr.title}</div>
      <div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-micro text-textMuted font-mono">
        {#if pr.author}
          <span>by {pr.author}</span>
        {/if}
        {#if hasDiffStats}
          <span>
            <span class="text-ok">+{pr.additions ?? 0}</span>
            <span class="text-danger ml-0.5">−{pr.deletions ?? 0}</span>
            {#if pr.changed_files !== undefined}
              <span class="ml-1">{pr.changed_files} {pr.changed_files === 1 ? "file" : "files"}</span>
            {/if}
          </span>
        {/if}
        {#if pr.comment_count !== undefined && pr.comment_count > 0}
          <span class="inline-flex items-center gap-0.5">
            <MessageSquare size={11} class="shrink-0" />
            {pr.comment_count}
          </span>
        {/if}
        {#if reviewLabel}
          <span class="gp-chip" data-tone={pr.review_decision === "APPROVED" ? "ok" : pr.review_decision === "CHANGES_REQUESTED" ? "danger" : "neutral"}>
            {reviewLabel}
          </span>
        {/if}
      </div>
    </div>

    <div class="space-y-1.5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-micro font-medium text-textMuted">Checks</span>
        <span class="gp-chip" data-tone={summary.tone}>{summary.label}</span>
      </div>

      {#if checkSlice.rows.length > 0}
        <ul class="space-y-1" data-pr-popover-checks>
          {#each checkSlice.rows as check, index (`${check.name}-${index}`)}
            {@const safeUrl = safeCheckUrl(check.details_url)}
            <li class="flex items-center justify-between gap-2 rounded-lg bg-background/60 px-2 py-1 text-micro">
              <div class="flex items-center gap-1.5 min-w-0">
                {#if check.status === "failure"}
                  <XCircle size={12} class="text-danger shrink-0" />
                {:else if check.status === "pending"}
                  <LoaderCircle size={12} class="text-warn shrink-0" />
                {:else if check.status === "success"}
                  <CheckCircle2 size={12} class="text-ok shrink-0" />
                {:else}
                  <HelpCircle size={12} class="text-textMuted shrink-0" />
                {/if}
                <span class="truncate text-textPrimary">{check.name || "Unnamed check"}</span>
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                <span class="font-mono {checkToneClass(check.status)}">{formatCheckConclusion(check)}</span>
                {#if safeUrl}
                  <button
                    type="button"
                    class="gp-icon-btn hover:text-accent"
                    onclick={() => onOpenUrl(safeUrl)}
                    title="Open check log on GitHub"
                    aria-label="Open log for {check.name || 'check'}"
                  >
                    <ExternalLink size={12} />
                  </button>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
        {#if checkSlice.hiddenPassing > 0 || checkSlice.hiddenOther > 0}
          <div class="text-micro text-textMuted font-mono" data-pr-popover-more>
            {#if checkSlice.hiddenPassing > 0}
              +{checkSlice.hiddenPassing} passing {checkSlice.hiddenPassing === 1 ? "check" : "checks"}
            {/if}
            {#if checkSlice.hiddenPassing > 0 && checkSlice.hiddenOther > 0}
              ·
            {/if}
            {#if checkSlice.hiddenOther > 0}
              +{checkSlice.hiddenOther} more {checkSlice.hiddenOther === 1 ? "check" : "checks"}
            {/if}
          </div>
        {/if}
      {:else}
        <div class="text-micro text-textMuted font-mono">No individual check details reported.</div>
      {/if}
    </div>
  </div>
{/if}
