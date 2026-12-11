<script lang="ts">
  /**
   * Pinned progress strip above the composer: shows the thread's live
   * execution plan checklist (TodoWrite, TaskCreate/TaskUpdate, Codex plan,
   * or ACP plan) and any running subagents or background tasks.
   *
   * One second ticker, only while something runs or a plan step is active and
   * the page is visible. The oldest few rows are listed; the rest are counted,
   * never dropped.
   */
  import { Bot, CheckCircle2, Circle, LoaderCircle, SquareTerminal } from "@lucide/svelte";
  import type { PlanStep, ThreadState } from "../../mavi/types";
  import { elapsed, planHeadline, progressHeadline, PROGRESS_ROWS, threadProgress } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let { thread }: { thread: ThreadState } = $props();

  let progress = $derived(threadProgress(thread));
  let expanded = $state(false);
  let planExpanded = $state(false);
  let now = $state(Date.now());

  let needsTicker = $derived(progress.items.length > 0 || progress.plan?.active !== null && progress.plan !== null);

  $effect(() => {
    if (!needsTicker) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let shown = $derived(expanded ? progress.items : progress.items.slice(0, PROGRESS_ROWS));
  let more = $derived(progress.items.length - shown.length);

  let planSteps = $derived(progress.plan ? (planExpanded ? progress.plan.steps : progress.plan.steps.slice(0, PROGRESS_ROWS)) : []);
  let moreSteps = $derived(progress.plan ? progress.plan.steps.length - planSteps.length : 0);
  let runningText = $derived(progressHeadline(progress));

  function stepDuration(step: PlanStep, currentNow: number): string {
    if (step.status === "completed") {
      if (step.startedAt !== null && step.completedAt !== null) return elapsed(step.startedAt, step.completedAt);
      return "";
    }
    if (step.status === "in_progress") {
      return elapsed(step.startedAt, currentNow);
    }
    return "--";
  }
</script>

{#if progress.plan || progress.items.length}
  <section class="mavi-progress gp-card text-meta" aria-label={progress.plan ? "Execution plan" : "Running now"}>
    {#if progress.plan}
      <header class="mavi-plan-head flex items-center justify-between gap-2 text-textPrimary" role="status">
        <span class="font-medium truncate">{planHeadline(progress.plan)}</span>
        {#if runningText}
          <span class="mavi-running-badge inline-flex items-center gap-1.5 text-ok shrink-0">
            <span class="mavi-running-dot" aria-hidden="true"></span>
            <span>{runningText}</span>
          </span>
        {/if}
      </header>
      <ul class="mavi-plan-list">
        {#each planSteps as step (step.id)}
          {@const label = step.status === "in_progress" && step.activeText ? step.activeText : step.text}
          {@const dur = stepDuration(step, now)}
          <li
            class="mavi-plan-row flex items-center gap-2 min-w-0"
            class:mavi-plan-active={step.status === "in_progress"}
            class:mavi-plan-pending={step.status === "pending"}
          >
            {#if step.status === "completed"}
              <CheckCircle2 size={13} class="text-ok shrink-0" aria-hidden="true" />
            {:else if step.status === "in_progress"}
              <LoaderCircle size={13} class="animate-spin text-accent shrink-0" aria-hidden="true" />
            {:else}
              <Circle size={13} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span
              class="truncate"
              class:text-textPrimary={step.status === "in_progress"}
              class:font-medium={step.status === "in_progress"}
              class:text-textSecondary={step.status !== "in_progress"}
              title={label}
            >{label}</span>
            {#if dur}
              <span class="ml-auto shrink-0 tabular-nums text-textMuted">{dur}</span>
            {/if}
          </li>
        {/each}
      </ul>
      {#if progress.plan.steps.length > PROGRESS_ROWS}
        <button type="button" class="gp-btn mavi-plan-more" data-variant="ghost" data-size="sm" onclick={() => (planExpanded = !planExpanded)}>
          {planExpanded ? "Show fewer steps" : `and ${moreSteps} more`}
        </button>
      {/if}
    {:else}
      <header class="flex items-center gap-2 text-textPrimary px-3 py-2" role="status">
        <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
        <span class="font-medium truncate">{runningText}</span>
      </header>
    {/if}

    {#if progress.items.length}
      <ul class="mavi-progress-list" class:mavi-progress-divider={Boolean(progress.plan)}>
        {#each shown as item (item.id)}
          <li class="mavi-work-row flex items-center gap-2 min-w-0">
            {#if item.kind === "subagent"}
              <Bot size={12} class="text-ok shrink-0" aria-hidden="true" />
            {:else}
              <SquareTerminal size={12} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span class="truncate text-textSecondary" title={item.label}>{item.label}</span>
            {#if item.since !== null}
              <span class="ml-auto shrink-0 tabular-nums text-textMuted">{elapsed(item.since, now)}</span>
            {:else if progress.plan}
              <span class="ml-auto shrink-0 text-ok">running</span>
            {/if}
          </li>
        {/each}
      </ul>
      {#if progress.items.length > PROGRESS_ROWS}
        <button type="button" class="gp-btn mavi-plan-more" data-variant="ghost" data-size="sm" onclick={() => (expanded = !expanded)}>
          {expanded ? "Show fewer" : `and ${more} more`}
        </button>
      {/if}
    {/if}
  </section>
{/if}

<style>
  .mavi-progress {
    padding: 0;
    margin: 0 0 8px;
    overflow: hidden;
  }
  .mavi-plan-head {
    padding: 7px 12px;
    background: rgb(var(--c-surface-hover) / 0.35);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-running-dot {
    width: 6px;
    height: 6px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-ok));
  }
  .mavi-plan-list {
    display: grid;
    max-height: 16rem;
    overflow-y: auto;
  }
  .mavi-plan-row {
    padding: 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-plan-row:last-child {
    border-bottom: 0;
  }
  .mavi-plan-active {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-plan-pending {
    opacity: 0.65;
  }
  .mavi-progress-list {
    padding: 6px 12px 8px;
    display: grid;
    gap: 4px;
    max-height: 16rem;
    overflow-y: auto;
  }
  .mavi-progress-divider {
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.65);
  }
  .mavi-plan-more {
    margin: 4px 8px 6px;
  }
</style>
