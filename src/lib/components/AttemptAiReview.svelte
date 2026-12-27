<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The AI review of one agent run's commits, inside its merge review panel,
   * and the switch that reviews finished runs of the repository by itself.
   * Nothing here approves, denies or lands anything.
   */
  import { onDestroy, onMount } from "svelte";
  import type { TaskRun } from "../workbench/client";
  import type { AttemptReview } from "../workbench/attemptReview";
  import {
    AI_REVIEW_POLL_MS,
    automaticReviewNote,
    isPending,
    readAttemptAiReview,
    setAutomaticAiReview,
    startAttemptAiReview,
    type AttemptAiReview,
  } from "../workbench/attemptAiReview";
  import { settingRestriction } from "../enterprise/restrictions";
  import { enterprisePolicyStore, loadEnterprisePolicy } from "../stores/enterprisePolicyStore";
  import { requestAiReview } from "../diff/aiReview";
  import { aiReadiness, describeAiTarget, harnessStore } from "../stores/harnessStore";
  import { askConfirm } from "../stores/modalStore";
  import { describeFailure } from "../ui/copy/describeFailure";
  import AiReviewPanel from "./AiReviewPanel.svelte";
  import Toggle from "./Toggle.svelte";

  let {
    run,
    range,
    onjump,
  }: {
    run: TaskRun;
    /** The commits the merge review is about now. */
    range: Pick<AttemptReview, "base_oid" | "head_oid" | "ended">;
    /** Opens the run's diff. */
    onjump: () => void;
  } = $props();

  let view = $state<AttemptAiReview | null>(null);
  let busy = $state(false);
  let error = $state("");
  let timer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const pending = $derived(isPending(view));
  /** Why the automatic switch is not the person's to change; the button above stays theirs. */
  const managed = $derived(settingRestriction($enterprisePolicyStore.status, "ai_review_ended_runs"));
  const reviewable = $derived(range.ended && range.head_oid !== range.base_oid);
  /** The answer is about commits the branch has since moved past. */
  const outdated = $derived(view !== null && view.head_oid !== "" && view.head_oid !== range.head_oid);

  async function step(body: () => Promise<AttemptAiReview | null>, verb: string, object: string): Promise<void> {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const next = await body();
      if (disposed) return;
      // The refusal may be that the model changed: read it again, so the next
      // question names the one a review would go to.
      if (isPending(view) && next?.status === "failed") void harnessStore.refreshAi();
      if (next) view = next;
    } catch (cause: unknown) {
      if (disposed) return;
      if (verb !== "read") void harnessStore.refreshAi();
      const copy = describeFailure({ verb, object }, cause);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      if (!disposed) {
        busy = false;
        askAgain();
      }
    }
  }

  /** Reads again soon while a review is on its way. A step under way does this when it ends. */
  function askAgain(): void {
    if (timer !== null) clearTimeout(timer);
    timer = isPending(view) ? setTimeout(() => void read(), AI_REVIEW_POLL_MS) : null;
  }

  const read = () => step(() => readAttemptAiReview(run.id), "read", "the AI review");

  const start = () =>
    step(
      () =>
        requestAiReview($aiReadiness, askConfirm, (confirmedModel) =>
          startAttemptAiReview(run.id, confirmedModel, $harnessStore.preferred),
        ),
      "start",
      "the AI review",
    );

  const toggle = (enabled: boolean) =>
    step(
      async () => {
        const saved = await setAutomaticAiReview(run.cwd, enabled, $aiReadiness, $harnessStore.preferred, askConfirm);
        return saved ? readAttemptAiReview(run.id) : null;
      },
      "change",
      "automatic AI review",
    );

  onMount(() => {
    void read();
    void loadEnterprisePolicy();
  });
  onDestroy(() => {
    disposed = true;
    if (timer !== null) clearTimeout(timer);
  });
</script>

<div class="flex w-full flex-col items-start gap-2" data-testid="attempt-ai-review">
  {#if reviewable}
    <button
      class="gp-btn"
      type="button"
      onclick={() => void start()}
      disabled={busy || pending || !$aiReadiness.ready}
      data-testid="attempt-ai-review-start"
      title={$aiReadiness.ready
        ? `Review what this run committed with ${describeAiTarget($aiReadiness)}`
        : ($aiReadiness.reason || "No model is available to review this run.")}
    >{view?.status === "queued" ? "Waiting to review…" : view?.status === "running" ? "Reviewing…" : view?.review ? "Review again with AI" : "Review with AI"}</button>
  {/if}
  {#if view?.error}<div class="gp-notice" data-tone="unknown" role="status">Not reviewed with AI. {view.error}</div>{/if}
  {#if view?.review}
    {#if outdated}<p class="text-micro text-warn" role="status">This AI review is of {view.head_oid.slice(0, 12)}. The branch has moved since.</p>{/if}
    <div class="w-full"><AiReviewPanel review={view.review} onJump={onjump} /></div>
    <p class="text-micro text-textMuted">AI findings never allow or block a merge.</p>
  {/if}
  <Toggle
    checked={view?.automatic != null}
    disabled={managed !== "" || busy || view === null || (view.automatic === null && !$aiReadiness.ready)}
    label="Review finished runs with AI automatically in this repository"
    description={automaticReviewNote(view?.automatic ?? null, $aiReadiness)}
    onchange={(next) => void toggle(next)}
  />
  {#if managed}
    <p class="text-micro text-textMuted" data-testid="attempt-ai-review-managed">{managed}</p>
  {:else if view?.automatic_error}<div class="gp-notice" data-tone="unknown" role="status">Couldn't check whether automatic AI review is on, so it is off. {view.automatic_error}</div>{/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</div>
