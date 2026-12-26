<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The whole file at a glance, on the right of the code: where the changes
   * and the language findings are, and which part is in view. The geometry is
   * the diff map's, counted in rows, so wrapped lines need no second version.
   */
  import { buildTicks, ratioFromPointer, scrollForRatio, viewportBand } from "../../diff/minimap";
  import { TONE_ADD, TONE_DEL } from "../../diff/rowModel";
  import { changeTones, problemTicks, type ChangeMark } from "./marginModel";
  import type { MarginView } from "./marginView";

  let {
    view,
    marks,
    visible,
    problems,
  }: {
    view: MarginView;
    marks: readonly ChangeMark[];
    visible: readonly number[] | null;
    /** The worst language finding per one-based line. */
    problems: ReadonlyMap<number, string>;
  } = $props();

  let ticks = $derived(buildTicks(changeTones(marks, visible, view.rows)));
  let band = $derived(viewportBand(view.topRow, view.rowsInView, view.rows, 1));
  let trouble = $derived(problemTicks(problems, view.rows));

  const shape = (tone: number) => (tone === TONE_ADD ? "added" : tone === TONE_DEL ? "deleted" : "modified");

  function follow(event: PointerEvent): void {
    const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
    view.scrollToRow(scrollForRatio(ratioFromPointer(event.clientY, box.top, box.height), view.rows, 1, view.rowsInView));
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<!-- Justified: pointer-only and marked presentation, exactly as the diff map
     and the blame age map are. A keyboard already scrolls the code, steps
     through the changes and opens each finding from its list. -->
<div
  class="relative h-full w-3 shrink-0 cursor-pointer touch-none select-none overflow-hidden bg-surface/90"
  title="Overview: click or drag to move through the file"
  role="presentation"
  data-testid="code-overview"
  onpointerdown={(event) => {
    if (event.button !== 0) return;
    // Keeps the caret in the editor.
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    follow(event);
  }}
  onpointermove={(event) => {
    if (event.buttons === 1) follow(event);
  }}
  onwheel={(event) => view.scrollBy(event.deltaY)}
>
  {#if band}
    <div
      class="pointer-events-none absolute inset-x-0 rounded-sm bg-accent/10 ring-1 ring-inset ring-accent/40"
      style="top: {band.topPct}%; height: {band.heightPct}%;"
      data-overview-window
    ></div>
  {/if}
  {#each ticks as tick (tick.key)}
    <div
      class="tick {shape(tick.tone)}"
      style="top: {tick.topPct}%; height: {tick.heightPct}%;"
      data-overview-change={shape(tick.tone)}
    ></div>
  {/each}
  {#each trouble as tick (tick.topPct)}
    <div
      class="problem {tick.severity === 'error' ? 'bg-danger error' : tick.severity === 'warning' ? 'bg-warn' : 'bg-textMuted'}"
      style="top: {tick.topPct}%;"
      data-overview-problem={tick.severity}
    ></div>
  {/each}
</div>

<style>
  /* Changes keep to the left lane and findings to the right one. */
  .tick {
    position: absolute;
    left: 1px;
    width: 6px;
    pointer-events: none;
  }
  .added {
    background: rgb(var(--c-ok));
  }
  .modified {
    background: repeating-linear-gradient(rgb(var(--c-warn)) 0 2px, transparent 2px 3px);
  }
  .deleted {
    background: rgb(var(--c-danger));
    clip-path: polygon(0 0, 100% 50%, 0 100%);
  }
  .problem {
    position: absolute;
    right: 1px;
    width: 4px;
    height: 4px;
    border-radius: var(--gp-r-full);
    pointer-events: none;
  }
  .error {
    border-radius: 0;
  }
</style>
