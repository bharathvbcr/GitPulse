<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A model's review of one diff: the button that asks for it, and what it
   * answered. With `review` set it only shows that one (an agent run's review,
   * which the backend keeps). Results live here and nowhere else: another
   * target clears them. Everything a model wrote is rendered as plain text.
   */
  import { onMount, untrack } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Loader from "@lucide/svelte/icons/loader";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    SEVERITY_LABELS,
    findingPlace,
    requestAiReview,
    reviewTargetKey,
    severityTone,
    skippedNote,
    type AiReview,
    type AiReviewFinding,
    type ReviewTarget,
  } from "../diff/aiReview";
  import { aiReadiness, describeAiTarget, harnessStore } from "../stores/harnessStore";
  import { askConfirm } from "../stores/modalStore";
  import { describeFailure } from "../ui/copy/describeFailure";

  let {
    repoPath = null,
    target = null,
    subject = "this diff",
    review = undefined,
    autostart = false,
    onJump = undefined,
    onClose = undefined,
  }: {
    repoPath?: string | null;
    target?: ReviewTarget | null;
    /** What is reviewed, after "Review ": "this commit". */
    subject?: string;
    /** A review made elsewhere: shown as it is, with no button. */
    review?: AiReview;
    /** Ask at once: the click that opened this panel was the request. */
    autostart?: boolean;
    /** Opens a finding's file, when the host can. */
    onJump?: (finding: AiReviewFinding) => void;
    onClose?: () => void;
  } = $props();

  let made = $state<AiReview | null>(null);
  let running = $state(false);
  let error = $state("");
  let guard: AsyncGuard | null = null;

  const targetKey = $derived(reviewTargetKey(repoPath, target));
  const shown = $derived(review ?? made);
  const ready = $derived($aiReadiness.ready);

  $effect(() => {
    void targetKey;
    // Also on unmount: an answer for another diff must not land here.
    return () => {
      untrack(() => {
        guard?.cancel();
        guard = null;
        made = null;
        error = "";
        running = false;
      });
    };
  });

  async function start(): Promise<void> {
    const repo = repoPath;
    const wanted = target;
    if (!repo || !wanted || running) return;
    const mine = createAsyncGuard();
    guard = mine;
    running = true;
    error = "";
    try {
      const next = await requestAiReview($aiReadiness, askConfirm, async (confirmedModel) => {
        // The question may have been answered after this diff was left.
        if (!mine.isLive()) return null;
        return harnessStore.reviewChanges(repo, wanted, confirmedModel);
      });
      if (!mine.isLive()) return;
      if (next) made = next;
      else if (!made) onClose?.();
    } catch (cause: unknown) {
      if (!mine.isLive()) return;
      const copy = describeFailure({ verb: "review", object: subject }, cause);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      if (mine.isLive()) running = false;
    }
  }

  onMount(() => {
    if (autostart) void start();
  });
</script>

<div class="space-y-2" data-testid="ai-review-panel">
  {#if !review}
    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="ai-review-start"
        disabled={running || !ready || !repoPath || !target}
        title={ready
          ? `Review ${subject} with ${describeAiTarget($aiReadiness)}`
          : ($aiReadiness.reason || `No model is available to review ${subject}.`)}
        onclick={() => void start()}
      >
        {#if running}
          <Loader size={12} class="animate-spin" />
          <span>Reviewing…</span>
        {:else}
          <Sparkles size={12} class="text-accent" />
          <span>{made ? "Review again" : "Review with AI"}</span>
        {/if}
      </button>
      {#if onClose}
        <button type="button" class="gp-btn" data-size="sm" onclick={onClose}>Close review</button>
      {/if}
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
  {#if shown}
    {@const skipped = skippedNote(shown)}
    <div class="space-y-2" data-testid="ai-review-result">
      {#if shown.unparsed}
        <div class="gp-notice" data-tone="unknown" role="status">
          Couldn't read the model's answer as findings, so this says nothing about the change.
        </div>
        {#if shown.generation.text}
          <pre class="max-h-40 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textMuted whitespace-pre-wrap break-words">{shown.generation.text}</pre>
        {/if}
      {:else}
        {#if shown.summary}
          <p class="text-meta text-textPrimary whitespace-pre-wrap break-words">{shown.summary}</p>
        {/if}
        {#if shown.findings.length === 0}
          <p class="text-meta text-textMuted">The model reported no problems.</p>
        {/if}
        {#each shown.findings as finding (finding.id)}
          <article class="rounded-lg border border-edge bg-surface px-3 py-2 space-y-1" data-testid="ai-review-finding" data-severity={finding.severity}>
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
              {#if finding.category}<span class="gp-chip" data-tone="neutral">{finding.category}</span>{/if}
              <span class="min-w-0 text-meta font-medium text-textPrimary break-words">{finding.title}</span>
            </div>
            {#if onJump && finding.anchor !== "general"}
              <button type="button" class="font-mono text-micro text-accent hover:underline break-all text-left" title="Show this place in the diff" onclick={() => onJump(finding)}>{findingPlace(finding)}</button>
            {:else}
              <div class="font-mono text-micro text-textMuted break-all">{findingPlace(finding)}</div>
            {/if}
            {#if finding.body}<p class="text-meta text-textMuted whitespace-pre-wrap break-words">{finding.body}</p>{/if}
            {#if finding.suggestion}
              <pre class="max-h-40 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.suggestion}</pre>
            {/if}
          </article>
        {/each}
      {/if}
      {#each shown.generation.warnings as warning}
        <div class="text-micro text-warn flex items-start gap-1">
          <AlertTriangle size={11} class="mt-px shrink-0" />
          <span class="break-words">{warning}</span>
        </div>
      {/each}
      {#if skipped}<p class="text-micro text-warn break-words" data-testid="ai-review-skipped">{skipped}</p>{/if}
      <p class="text-micro text-textMuted">
        <span class="font-mono">{shown.generation.model}</span> · AI output. It can be wrong or miss problems. Nothing was approved or posted.
      </p>
    </div>
  {/if}
</div>
