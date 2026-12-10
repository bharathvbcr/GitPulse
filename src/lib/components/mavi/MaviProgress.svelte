<script lang="ts">
  /**
   * Unified docked turn-status strip above `MaviComposer`: displays the active
   * turn phase, wait countdowns (compaction, retry backoff, rate limit reset),
   * unexplained stall badges (>= 30s), total turn elapsed time, and a unified
   * running list of foreground tools, `Task`/`Agent` subagents, and background
   * tasks.
   *
   * One `createAdaptiveTimer` drives every timer in the strip while active.
   * Collapses to one compact header row in narrow split panes (< 740px).
   */
  import { Bot, LoaderCircle, SquareTerminal, TriangleAlert, Wrench } from "@lucide/svelte";
  import type { ThreadState } from "../../mavi/types";
  import {
    elapsed,
    formatPhaseHeader,
    PROGRESS_ROWS,
    threadProgress,
    unexplainedStallSecs,
  } from "../../mavi/progress";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let {
    thread,
    working = false,
    root = null,
  }: {
    thread: ThreadState;
    working?: boolean;
    root?: string | null;
  } = $props();

  let progress = $derived(threadProgress(thread, { working, root }));
  let expanded = $state(false);
  let now = $state(Date.now());

  $effect(() => {
    if (!progress.active) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let headerText = $derived(formatPhaseHeader(progress, working, now));
  let stallSecs = $derived(unexplainedStallSecs(progress, working, now));
  let turnElapsed = $derived(working ? elapsed(progress.turnStartedAt, now) : "");
  let shown = $derived(expanded ? progress.items : progress.items.slice(0, PROGRESS_ROWS));
  let more = $derived(progress.items.length - shown.length);
</script>

{#if progress.active}
  <section class="mavi-progress gp-card text-meta" data-testid="mavi-progress-strip" aria-label="Turn status">
    <header class="mavi-progress-head flex items-center gap-2 text-textPrimary min-w-0" role="status" aria-live="polite">
      {#if stallSecs !== null}
        <TriangleAlert size={12} class="text-warn shrink-0" aria-hidden="true" />
      {:else}
        <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
      {/if}
      <span class="font-medium truncate">{headerText}</span>
      {#if stallSecs !== null}
        <span class="gp-chip shrink-0 tabular-nums" data-tone="warn" data-testid="mavi-stall-badge">
          No progress {elapsed(now - stallSecs * 1000, now)}
        </span>
      {/if}
      {#if progress.items.length > 0}
        <span class="mavi-progress-compact-count gp-chip shrink-0 tabular-nums" data-kind="count">
          {progress.items.length} running
        </span>
      {/if}
      {#if turnElapsed}
        <span class="ml-auto shrink-0 tabular-nums text-textMuted" data-testid="mavi-turn-elapsed">{turnElapsed}</span>
      {/if}
    </header>
    {#if progress.items.length > 0}
      <ul class="mavi-progress-list">
        {#each shown as item (item.id)}
          <li class="flex items-center gap-2 min-w-0" data-running-kind={item.kind}>
            {#if item.kind === "tool"}
              <Wrench size={12} class="text-textMuted shrink-0" aria-hidden="true" />
            {:else if item.kind === "subagent"}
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
        <button
          type="button"
          class="mavi-progress-more gp-btn mt-1"
          data-variant="ghost"
          data-size="sm"
          onclick={() => (expanded = !expanded)}
        >
          {expanded ? "Show fewer" : `and ${more} more`}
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
  .mavi-progress-compact-count {
    display: none;
  }
  @container (max-width: 740px) {
    .mavi-progress {
      padding: 6px 10px;
    }
    .mavi-progress-list,
    .mavi-progress-more {
      display: none;
    }
    .mavi-progress-compact-count {
      display: inline-flex;
    }
  }
</style>
