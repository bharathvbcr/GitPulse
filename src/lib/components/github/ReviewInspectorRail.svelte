<script lang="ts">
  import { AlertTriangle, PanelRightClose, RefreshCw } from "@lucide/svelte";
  import { shortHash } from "../../format";
  import { selectInspectorSections, type PrReviewSessionState } from "../../github/prReviewSession";
  import type { PrReviewVerdict } from "../../github/types";

  interface Props {
    number: number;
    state: PrReviewSessionState;
    open: boolean;
    busy?: boolean;
    onJumpToLine: (filePath: string, line: number, side?: string) => void;
    onSubmitPendingReview: (verdict: PrReviewVerdict, body: string) => Promise<boolean> | boolean | Promise<void> | void;
    onDiscardPendingReview: () => Promise<void> | void;
    onRefresh: () => Promise<void> | void;
    onCollapse: () => void;
  }

  let {
    number,
    state: reviewState,
    open,
    busy = false,
    onJumpToLine,
    onSubmitPendingReview,
    onDiscardPendingReview,
    onRefresh,
    onCollapse,
  }: Props = $props();

  let activeFilter = $state<"pending" | "open" | "outdated">("pending");
  let summaryBody = $state("");
  let summaryDirty = $state(false);
  let syncedReviewId = $state<string | null>(null);
  let verdict = $state<PrReviewVerdict>("comment");

  $effect(() => {
    const pending = reviewState.pendingReview;
    const nextId = pending?.id ?? null;
    if (nextId !== syncedReviewId) {
      syncedReviewId = nextId;
      summaryBody = pending?.body ?? "";
      summaryDirty = false;
    } else if (!summaryDirty && pending && summaryBody !== pending.body) {
      summaryBody = pending.body;
    }
  });

  const sections = $derived(selectInspectorSections(reviewState));
  const pendingCount = $derived(sections.pending.length);
  const hasPendingReview = $derived(reviewState.pendingReview !== null);
  const mutating = $derived(busy || reviewState.phase === "mutating");

  const visibleRows = $derived(
    activeFilter === "pending"
      ? sections.pending
      : activeFilter === "open"
        ? sections.openThreads
        : sections.outdatedThreads,
  );

  async function handleSubmit() {
    if (!hasPendingReview || mutating) return;
    const submitted = await onSubmitPendingReview(verdict, summaryBody);
    if (submitted === true) {
      summaryBody = "";
      summaryDirty = false;
    }
  }
</script>

<aside
  class="w-full lg:w-80 shrink-0 rounded-xl border border-edge bg-surface flex flex-col overflow-hidden"
  aria-label="Review Inspector"
  data-testid="review-inspector-rail"
>
  <!-- Top Header & Filter Tabs -->
  <div class="px-3 py-2.5 bg-background/50 space-y-2">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-2 min-w-0">
        <h3 class="text-xs font-semibold text-textPrimary truncate">Review Inspector</h3>
        <span class="text-micro font-mono text-textMuted">PR #{number}</span>
      </div>
      <div class="flex items-center gap-1">
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Refresh review threads"
          title="Refresh review threads from GitHub"
          disabled={reviewState.phase === "loading" || mutating}
          onclick={() => void onRefresh()}
        >
          <RefreshCw size={12} class={reviewState.phase === "loading" ? "animate-spin" : ""} />
        </button>
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Collapse Review Inspector"
          title="Collapse Review Inspector"
          onclick={onCollapse}
        >
          <PanelRightClose size={13} />
        </button>
      </div>
    </div>

    {#if reviewState.headDrifted}
      <div
        class="flex items-start gap-1.5 rounded-lg border border-warn/35 bg-warn/10 px-2 py-1.5 text-micro text-textPrimary"
        role="status"
        data-testid="review-head-drift-banner"
      >
        <AlertTriangle size={12} class="shrink-0 text-warn mt-0.5" />
        <span class="min-w-0 flex-1">
          New commits pushed ({shortHash(reviewState.remoteHeadOid)}). Refresh the diff before submitting.
        </span>
      </div>
    {/if}

    {#if reviewState.error}
      <div class="rounded-lg border border-danger/35 bg-danger/10 px-2 py-1.5 text-micro text-danger" role="alert">
        {reviewState.error}
      </div>
    {/if}

    <div class="gp-segmented flex w-full p-0.5!" role="tablist" aria-label="Review Inspector filters">
      <button
        type="button"
        role="tab"
        aria-selected={activeFilter === "pending"}
        data-active={activeFilter === "pending" ? "true" : "false"}
        data-testid="inspector-tab-pending"
        class="gp-seg-btn flex-1 px-1.5! text-micro"
        onclick={() => (activeFilter = "pending")}
      >
        Pending ({sections.pending.length})
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeFilter === "open"}
        data-active={activeFilter === "open" ? "true" : "false"}
        data-testid="inspector-tab-open"
        class="gp-seg-btn flex-1 px-1.5! text-micro"
        onclick={() => (activeFilter = "open")}
      >
        Open threads ({sections.openThreads.length})
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeFilter === "outdated"}
        data-active={activeFilter === "outdated" ? "true" : "false"}
        data-testid="inspector-tab-outdated"
        class="gp-seg-btn flex-1 px-1.5! text-micro"
        onclick={() => (activeFilter = "outdated")}
      >
        Outdated ({sections.outdatedThreads.length})
      </button>
    </div>
  </div>

  <!-- Middle: Clickable Summary Rows -->
  <div class="max-h-72 overflow-y-auto p-1.5 space-y-1">
    {#if reviewState.phase === "loading" && visibleRows.length === 0}
      <div class="px-2 py-3 text-micro text-textMuted">Syncing GitHub review threads…</div>
    {:else if visibleRows.length === 0}
      <div class="px-2 py-3 text-micro text-textMuted">
        {#if activeFilter === "pending"}
          No pending comments yet. Click a diff line to start a pending review.
        {:else if activeFilter === "open"}
          No unresolved review threads.
        {:else}
          No outdated review threads.
        {/if}
      </div>
    {:else}
      {#each visibleRows as row (row.id)}
        <button
          type="button"
          class="w-full text-left rounded-lg px-2.5 py-2 hover:bg-background/70 transition-colors flex flex-col gap-0.5"
          data-testid="inspector-row"
          onclick={() => onJumpToLine(row.path, row.line, row.side)}
        >
          <div class="flex items-center justify-between gap-2">
            <span class="font-mono text-micro text-accent truncate">{row.path}</span>
            <span class="font-mono text-micro text-textMuted shrink-0">L{row.line}</span>
          </div>
          <p class="text-micro text-textMuted truncate">{row.body}</p>
        </button>
      {/each}
    {/if}
  </div>

  <!-- Bottom: Anchored Finish Review Card -->
  {#if open}
    <div class="p-3 bg-background/60 space-y-2.5" data-testid="finish-review-panel">
      <div class="flex items-center justify-between gap-2">
        <h4 class="text-xs font-semibold text-textPrimary">Finish review</h4>
        <span class="text-micro text-textMuted">{pendingCount} pending</span>
      </div>

      <textarea
        class="gp-field-multi w-full min-h-16 text-xs font-sans resize-none"
        placeholder="Leave a summary comment…"
        aria-label="Pending review summary for #{number}"
        bind:value={summaryBody}
        oninput={() => (summaryDirty = true)}
        disabled={mutating || !hasPendingReview}
      ></textarea>

      <div class="grid grid-cols-3 gap-1.5" role="radiogroup" aria-label="Review verdict">
        <button
          type="button"
          role="radio"
          aria-checked={verdict === "comment"}
          class="px-2 py-1 rounded-lg border text-micro font-medium transition-colors {verdict === 'comment'
            ? 'border-accent bg-accent/15 text-accent'
            : 'border-edge bg-surface text-textMuted hover:text-textPrimary'}"
          disabled={mutating || !hasPendingReview}
          onclick={() => (verdict = "comment")}
        >
          Comment
        </button>
        <button
          type="button"
          role="radio"
          aria-checked={verdict === "approve"}
          class="px-2 py-1 rounded-lg border text-micro font-medium transition-colors {verdict === 'approve'
            ? 'border-accent bg-accent/15 text-accent'
            : 'border-edge bg-surface text-textMuted hover:text-textPrimary'}"
          disabled={mutating || !hasPendingReview}
          onclick={() => (verdict = "approve")}
        >
          Approve
        </button>
        <button
          type="button"
          role="radio"
          aria-checked={verdict === "request_changes"}
          class="px-2 py-1 rounded-lg border text-micro font-medium transition-colors {verdict === 'request_changes'
            ? 'border-accent bg-accent/15 text-accent'
            : 'border-edge bg-surface text-textMuted hover:text-textPrimary'}"
          disabled={mutating || !hasPendingReview}
          onclick={() => (verdict = "request_changes")}
        >
          Request changes
        </button>
      </div>

      <button
        type="button"
        class="gp-btn w-full justify-center"
        data-variant="primary"
        data-size="sm"
        disabled={mutating || !hasPendingReview}
        data-testid="submit-pending-review-btn"
        onclick={() => void handleSubmit()}
      >
        Submit review{pendingCount > 0 ? ` (${pendingCount})` : ""}
      </button>

      {#if hasPendingReview}
        <button
          type="button"
          class="w-full text-center text-micro text-textMuted hover:text-danger transition-colors py-0.5"
          disabled={mutating}
          data-testid="discard-pending-review-btn"
          onclick={() => void onDiscardPendingReview()}
        >
          Discard pending review
        </button>
      {/if}
    </div>
  {/if}
</aside>
