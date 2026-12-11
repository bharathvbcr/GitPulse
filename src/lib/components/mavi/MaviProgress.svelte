<script lang="ts">
  /**
   * What the open thread has running that its turn rows do not show: subagents
   * still working, and the background tasks Claude Code lists (a long command
   * sent to the background keeps running after its turn ends, with nothing on
   * screen to say so).
   *
   * One second ticker, only while something runs and the page is visible.
   * The oldest few are listed; the rest are counted, never dropped.
   */
  import { Bot, CheckCircle2, Circle, ListChecks, LoaderCircle, SquareTerminal } from "@lucide/svelte";
  import type { ThreadState } from "../../mavi/types";
  import { elapsed, progressHeadline, PROGRESS_ROWS, threadProgress } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let { thread }: { thread: ThreadState } = $props();

  let progress = $derived(threadProgress(thread));
  let expanded = $state(false);
  let planExpanded = $state(false);
  let now = $state(Date.now());

  $effect(() => {
    if (progress.items.length === 0) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let shown = $derived(expanded ? progress.items : progress.items.slice(0, PROGRESS_ROWS));
  let more = $derived(progress.items.length - shown.length);
  let shownPlan = $derived(planExpanded ? progress.plan : progress.plan.slice(0, PROGRESS_ROWS));
  let morePlan = $derived(progress.plan.length - shownPlan.length);
  let hasActiveStep = $derived(progress.plan.some((s) => s.status === "in_progress"));
</script>

{#if progress.items.length || progress.planTotal > 0}
  <section class="mavi-progress gp-card text-meta" aria-label="Running now" data-testid="mavi-progress">
    <header class="flex items-center gap-2 text-textPrimary" role="status">
      {#if progress.items.length > 0 || hasActiveStep}
        <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
      {:else}
        <ListChecks size={12} class="text-ok shrink-0" aria-hidden="true" />
      {/if}
      <span class="font-medium truncate">{progressHeadline(progress)}</span>
    </header>
    {#if progress.items.length > 0}
      <ul class="mavi-progress-list">
        {#each shown as item (item.id)}
          <li class="flex items-center gap-2 min-w-0">
            {#if item.kind === "subagent"}
              <Bot size={12} class="text-textMuted shrink-0" aria-hidden="true" />
            {:else}
              <SquareTerminal size={12} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span class="truncate text-textSecondary" title={item.label}>{item.label}</span>
            {#if item.since !== null}
              <span class="ml-auto shrink-0 tabular-nums text-textMuted">{elapsed(item.since, now)}</span>
            {/if}
          </li>
        {/each}
      </ul>
      {#if progress.items.length > PROGRESS_ROWS}
        <button type="button" class="gp-btn mt-1" data-variant="ghost" data-size="sm" onclick={() => (expanded = !expanded)}>
          {expanded ? "Show fewer" : `and ${more} more`}
        </button>
      {/if}
    {/if}
    {#if progress.planTotal > 0}
      <ul class="mavi-progress-list" class:mavi-plan-divider={progress.items.length > 0} data-testid="mavi-plan-list" aria-label="Execution plan">
        {#each shownPlan as step (step.id)}
          {@const label = step.status === "in_progress" && step.activeForm ? step.activeForm : step.content}
          <li class="flex items-center gap-2 min-w-0" data-testid="mavi-plan-step" data-status={step.status}>
            {#if step.status === "completed"}
              <CheckCircle2 size={12} class="text-ok shrink-0" aria-hidden="true" />
            {:else if step.status === "in_progress"}
              <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
            {:else}
              <Circle size={12} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span
              class="truncate"
              class:text-textMuted={step.status === "completed"}
              class:line-through={step.status === "completed"}
              class:text-textPrimary={step.status === "in_progress"}
              class:font-medium={step.status === "in_progress"}
              class:text-textSecondary={step.status === "pending"}
              title={label}
            >{label}</span>
          </li>
        {/each}
      </ul>
      {#if progress.plan.length > PROGRESS_ROWS}
        <button
          type="button"
          class="gp-btn mt-1"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-plan-toggle"
          onclick={() => (planExpanded = !planExpanded)}
        >
          {planExpanded ? "Show fewer" : `and ${morePlan} more`}
        </button>
      {/if}
    {/if}
  </section>
{/if}

<style>
  .mavi-progress {
    padding: 8px 12px;
    margin: 0 0 8px;
  }
  .mavi-progress-list {
    margin-top: 6px;
    display: grid;
    gap: 4px;
    max-height: 16rem;
    overflow-y: auto;
  }
  .mavi-plan-divider {
    padding-top: 6px;
    border-top: 1px solid rgb(var(--c-border) / 0.5);
  }
</style>
