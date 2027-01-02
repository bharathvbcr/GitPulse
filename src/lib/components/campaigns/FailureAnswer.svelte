<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!--
  @component
  The answer to "Why did this fail?" for one campaign step. It names suspects, never a
  cause: a trace found by reading narrows, and only replays support or refute a suspect.
-->
<script lang="ts">
  import FlaskConical from "@lucide/svelte/icons/flask-conical";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import X from "@lucide/svelte/icons/x";
  import { formatDate, plural, withoutTrailingPeriod } from "../../format";
  import {
    categoryLabel,
    nextExperiment,
    replayLabel,
    transcriptsReadAt,
    type FailureQuestion,
    type NextExperiment,
    type SuspectStatus,
    type TraceStep,
  } from "../../trace/failureAnalysis";
  import { withUnseenShown } from "../../workbench/postLandRestack";

  interface Props {
    id: string;
    question: FailureQuestion;
    onclose: () => void;
    onretry: () => void;
  }

  let { id, question, onclose, onretry }: Props = $props();

  let closeButton = $state<HTMLButtonElement>();
  const answer = $derived(question.answer);
  const analysis = $derived(answer.phase === "ready" ? answer.analysis : null);
  const next = $derived(analysis && nextExperiment(analysis));
  const readAt = $derived(analysis && transcriptsReadAt(analysis));
  const title = $derived(withUnseenShown(question.title));
  const heard = $derived.by(() => {
    if (answer.phase === "loading") return "Reading what was recorded about this step…";
    if (!analysis) return "";
    if (!analysis.failure) return "There is nothing to examine.";
    return `${plural(analysis.suspects_total, "suspect")}, ${plural(analysis.gaps_total, "thing")} not observed.`;
  });

  const TONES: Record<SuspectStatus, string> = { suspected: "neutral", supported: "warn", refuted: "unknown" };

  /** A time of the record, or "" for one that can't be read. */
  function when(at: string): string {
    const ms = Date.parse(at);
    return ms > 0 ? formatDate(Math.floor(ms / 1000)) : "";
  }

  /** A reason or a gap, with the analyzer's names of inputs and error classes as words. */
  function plain(text: string): string {
    return withUnseenShown(text).replace(/\b(?:input|error class) [a-z_]+/g, (name) => name.replaceAll("_", " "));
  }

  /** The error takes its button away with it, so focus moves first. */
  function retry() {
    closeButton?.focus();
    onretry();
  }

  function replaysNeeded({ needed }: NextExperiment): string {
    const parts = [
      needed.change > 0 ? `${needed.change} with this change` : "",
      needed.baseline > 0 ? `${needed.baseline} without any change` : "",
    ].filter(Boolean);
    return parts.length > 0 ? `One replay settles nothing: run at least ${parts.join(" and ")}.` : "";
  }
</script>

{#snippet stepLine(step: TraceStep)}
  <p class="min-w-0 wrap-anywhere">{withUnseenShown(step.label)}</p>
  <p class="text-micro text-textMuted font-mono break-all">
    {step.step}{#if when(step.at)}<span class="font-sans">{" · "}<time datetime={step.at}>{when(step.at)}</time></span>{/if}
  </p>
{/snippet}

{#snippet heading(text: string)}
  <h5 class="text-micro font-semibold text-textMuted">{text}</h5>
{/snippet}

<section
  {id}
  class="gp-card relative p-3 bg-surface flex flex-col gap-3 text-meta text-textPrimary"
  aria-labelledby={`${id}-title`}
  aria-busy={answer.phase === "loading"}
  data-testid="failure-answer"
  data-phase={answer.phase}
>
  <div class="flex items-start justify-between gap-2">
    <h4 id={`${id}-title`} class="text-xs font-semibold min-w-0 wrap-anywhere">Why “{title}” did not pass</h4>
    <button bind:this={closeButton} type="button" class="gp-btn relative shrink-0" data-size="sm" onclick={onclose} data-testid="failure-answer-close">
      <X size={11} />
      <span>Close<span class="sr-only"> the answer about {title}</span></span>
    </button>
  </div>

  <p role="status" class={answer.phase === "loading" ? "text-textMuted" : "sr-only"}>{heard}</p>

  {#if answer.phase === "error"}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1 wrap-anywhere">This step couldn't be examined. {answer.message}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retry} data-testid="failure-answer-retry">
        <RefreshCw size={11} />
        <span>Try again</span>
      </button>
    </div>
  {:else if analysis}
    {#if analysis.truncated}
      <p class="gp-notice text-meta" data-tone="warn" data-testid="failure-answer-cut">
        This answer is incomplete: part of the record was not read, or a list below was cut. An earlier cause may be missing.
      </p>
    {/if}

    {#if analysis.available}
      <p class="text-textMuted" data-testid="failure-answer-age" data-stale={analysis.ledger.stale}>
        {#if readAt}
          Waylode last read the agents' transcripts on <time datetime={readAt}>{when(readAt)}</time>.{#if analysis.ledger.stale}{" "}What an agent did after that may be missing here.{/if}
        {:else}
          No finished read of the agents' transcripts is recorded, so what an agent did may be missing here.
        {/if}
      </p>
    {/if}

    {#if !analysis.failure}
      <p class="gp-notice text-meta" data-tone="unknown" data-testid="failure-answer-empty">
        <span class="min-w-0 wrap-anywhere">
          Nothing could be examined{analysis.note ? `: ${withUnseenShown(withoutTrailingPeriod(analysis.note))}` : ""}.
          {#if !analysis.available}
            This repository has no activity ledger to look in, so that does not show that nothing failed.
          {/if}
        </span>
      </p>
    {:else}
      <div class="flex flex-col gap-0.5" data-testid="failure-answer-step">
        {@render heading("Step examined")}
        {@render stepLine(analysis.failure)}
        {#if analysis.failure.error_class}
          <p>Kind of error: {analysis.failure.error_class.replaceAll("_", " ")}</p>
        {/if}
        {#if analysis.note}
          <p class="text-textMuted">Note: {withUnseenShown(withoutTrailingPeriod(analysis.note))}.</p>
        {/if}
      </div>

      <div class="flex flex-col gap-1.5">
        {@render heading("Suspects, most likely first")}
        {#if analysis.suspects.length === 0}
          <p data-testid="failure-answer-no-suspects">
            Nothing that was recorded points to a suspect. That does not mean there is no cause: see what was not observed.
          </p>
        {:else}
          <p class="text-textMuted">
            These are leads, not a proven cause. Reading the record only narrows down where to look; replays that change one input support or refute a suspect.
          </p>
          <ol class="flex flex-col gap-1.5" data-testid="failure-answer-suspects">
            {#each analysis.suspects as suspect, i (i)}
              <li class="rounded-md border border-edge p-2 flex flex-col gap-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-medium">{i + 1}. {categoryLabel(suspect.category)}</span>
                  <span class="gp-chip" data-tone="neutral">{suspect.confidence} confidence</span>
                  <span class="gp-chip" data-tone={TONES[suspect.status]}>{replayLabel(analysis, suspect)}</span>
                </div>
                {@render stepLine(suspect)}
                <ul class="list-disc pl-4 flex flex-col gap-0.5">
                  {#each suspect.evidence as line, at (at)}
                    <li class="wrap-anywhere first-letter:uppercase">{plain(line)}</li>
                  {/each}
                </ul>
                {#if suspect.evidence_total > suspect.evidence.length}
                  <p class="text-micro text-textMuted">{suspect.evidence.length} of {suspect.evidence_total} reasons are shown.</p>
                {/if}
              </li>
            {/each}
          </ol>
          {#if analysis.suspects_total > analysis.suspects.length}
            <p class="text-micro text-textMuted">{analysis.suspects.length} of {analysis.suspects_total} suspects are shown.</p>
          {/if}
        {/if}
      </div>

      {#if analysis.first_divergence}
        <div class="flex flex-col gap-0.5" data-testid="failure-answer-divergence">
          {@render heading("Where it first went another way")}
          <p class="wrap-anywhere first-letter:uppercase">{withUnseenShown(analysis.first_divergence.reason)}.</p>
          {@render stepLine(analysis.first_divergence)}
        </div>
      {/if}

      {#if analysis.suspects.length > 0}
        <div class="gp-notice text-meta" data-tone="info" data-testid="failure-answer-next">
          <FlaskConical size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
          <div class="min-w-0 flex-1 flex flex-col gap-1">
            {@render heading(analysis.failure.never_ran ? "What to ask next" : "Next experiment")}
            {#if analysis.failure.never_ran}
              <p class="wrap-anywhere">{analysis.suspects[0]?.swap}</p>
            {:else if next}
              <p class="wrap-anywhere">For suspect {next.place}: {next.suspect.swap}</p>
              <p>{replaysNeeded(next)}</p>
              <p class="text-textMuted">
                Waylode doesn't run replays by itself. Run one, or ask an agent to, and have the agent record how it went: it counts here the next time you ask.
              </p>
            {:else}
              <p>Replays have supported or refuted every suspect shown, so none is left to test.</p>
            {/if}
          </div>
        </div>
      {/if}
    {/if}

    {#if analysis.failure || analysis.gaps.length > 0}
      <div class="flex flex-col gap-0.5" data-testid="failure-answer-gaps">
        {@render heading("What was not observed")}
        {#if analysis.gaps.length === 0}
          <p>No gap is recorded for this step.</p>
        {:else}
          <p class="text-textMuted">A cause in one of these would not show up above.</p>
          <ul class="list-disc pl-4 flex flex-col gap-0.5">
            {#each analysis.gaps as gap, i (i)}
              <li class="wrap-anywhere first-letter:uppercase">{plain(gap)}</li>
            {/each}
          </ul>
          {#if analysis.gaps_total > analysis.gaps.length}
            <p class="text-micro text-textMuted">{analysis.gaps.length} of {analysis.gaps_total} gaps are shown.</p>
          {/if}
        {/if}
      </div>
    {/if}
  {/if}
</section>
