<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What the open thread has under way that its turn rows do not show: the
   * plan the agent keeps, subagents still working, and the background tasks
   * Claude Code lists (a long command sent to the background keeps running
   * after its turn ends, with nothing on screen to say so).
   *
   * One second ticker, only while something runs and the page is visible.
   * The oldest few are listed; the rest are counted, never dropped.
   */
  import Bot from "@lucide/svelte/icons/bot";
  import Circle from "@lucide/svelte/icons/circle";
  import CircleCheck from "@lucide/svelte/icons/circle-check";
  import CircleDot from "@lucide/svelte/icons/circle-dot";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import type { ThreadState } from "../../mavi/types";
  import { elapsed, planHeadline, planRows, progressHeadline, PROGRESS_ROWS, threadProgress } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let { thread }: { thread: ThreadState } = $props();

  let progress = $derived(threadProgress(thread));
  let expanded = $state(false);
  let wholePlan = $state(false);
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
  let nextSteps = $derived(planRows(progress.plan, false));
  let steps = $derived(wholePlan ? planRows(progress.plan, true) : nextSteps);
</script>

{#if progress.plan.length}
  <section class="mavi-progress gp-card text-meta" aria-label="The agent's plan" data-testid="mavi-plan">
    <header class="flex items-center gap-2 text-textPrimary" role="status">
      <span class="font-medium truncate">{planHeadline(progress.plan)}</span>
    </header>
    <ul class="mavi-progress-list">
      {#each steps as step (step.id)}
        {@const label = (step.status === "in_progress" && step.activeText) || step.text}
        <li class="flex items-center gap-2 min-w-0">
          {#if step.status === "completed"}
            <CircleCheck size={12} class="text-ok shrink-0" role="img" aria-label="Done" />
          {:else if step.status === "in_progress"}
            <CircleDot size={12} class="text-accent shrink-0" role="img" aria-label="In progress" />
          {:else}
            <Circle size={12} class="text-textMuted shrink-0" role="img" aria-label="To do" />
          {/if}
          <span class="truncate {step.status === 'in_progress' ? 'text-textPrimary' : 'text-textMuted'}" title={label}>{label}</span>
        </li>
      {/each}
    </ul>
    {#if progress.plan.length > nextSteps.length}
      <button type="button" class="gp-btn mt-1" data-variant="ghost" data-size="sm" onclick={() => (wholePlan = !wholePlan)}>
        {wholePlan ? "Show only what is next" : `Show all ${progress.plan.length} steps`}
      </button>
    {/if}
  </section>
{/if}

{#if progress.items.length}
  <section class="mavi-progress gp-card text-meta" aria-label="Running now">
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
          <span class="truncate text-textMuted" title={item.label}>{item.label}</span>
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
