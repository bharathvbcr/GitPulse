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
  import { Bot, CheckCircle2, Circle, LoaderCircle, SquareTerminal } from "@lucide/svelte";
  import type { ThreadState } from "../../mavi/types";
  import { elapsed, progressHeadline, PROGRESS_ROWS, threadProgress } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let { thread }: { thread: ThreadState } = $props();

  let progress = $derived(threadProgress(thread));
  let planSteps = $derived(thread.plan ?? []);
  let planCompleted = $derived(planSteps.filter((s) => s.status === "completed").length);
  let expanded = $state(false);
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
</script>

{#if progress.items.length || planSteps.length}
  <section class="mavi-progress gp-card text-meta" aria-label="Running now">
    {#if progress.items.length}
      <header class="flex items-center gap-2 text-textPrimary" role="status">
        <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
        <span class="font-medium truncate">{progressHeadline(progress)}</span>
      </header>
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
    {#if planSteps.length}
      <div class:mt-2={progress.items.length > 0} data-testid="mavi-plan-checklist">
        <div class="flex items-center justify-between gap-2 text-textPrimary">
          <span class="font-medium">Execution plan ({planCompleted} of {planSteps.length})</span>
          <span class="font-mono text-micro text-textMuted tabular-nums">
            {Math.round((planCompleted / planSteps.length) * 100)}%
          </span>
        </div>
        <ul class="mavi-progress-list">
          {#each planSteps as step (step.id)}
            <li class="flex items-center gap-2 min-w-0">
              {#if step.status === "completed"}
                <CheckCircle2 size={12} class="text-ok shrink-0" aria-hidden="true" />
                <span class="truncate text-textMuted line-through" title={step.content}>{step.content}</span>
              {:else if step.status === "in_progress"}
                <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
                <span class="truncate text-textPrimary font-medium" title={step.activeForm ?? step.content}>
                  {step.activeForm ?? step.content}
                </span>
              {:else}
                <Circle size={12} class="text-textMuted shrink-0" aria-hidden="true" />
                <span class="truncate text-textSecondary" title={step.content}>{step.content}</span>
              {/if}
            </li>
          {/each}
        </ul>
      </div>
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
</style>
