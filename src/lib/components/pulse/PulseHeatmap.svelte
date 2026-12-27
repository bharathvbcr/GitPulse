<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { computeHeatmap } from "../../pulse/metrics";
  import type { HeatmapDay, PulseCommitSummary } from "../../pulse/types";
  import { repoStore } from "../../stores/repoStore";
  import { filterStore } from "../../stores/filterStore";
  import { focusGridCell, nextGridCell, type GridCell } from "../../dom/dataGrid";
  import SettingSegment from "../SettingSegment.svelte";
  import Activity from "@lucide/svelte/icons/activity";

  let {
    commits = [],
    now = Date.now(),
  }: {
    commits: readonly PulseCommitSummary[];
    now?: number;
  } = $props();

  const dayNames = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

  let mode = $state<"count" | "churn">("count");
  let hoveredDay = $state<HeatmapDay | null>(null);

  const weeks = $derived(computeHeatmap(commits, 53, now, mode));

  let gridEl = $state<HTMLElement | null>(null);
  let focusedCell = $state<GridCell | null>(null);
  // The one cell in the Tab order: today until the reader moves elsewhere.
  const tabCell = $derived(
    focusedCell ?? { row: new Date(now).getDay(), col: weeks.length - 1 },
  );

  // Determine month labels across the top
  const monthLabels = $derived.by(() => {
    const labels: { name: string; weekIndex: number }[] = [];
    let lastMonth = -1;

    for (const week of weeks) {
      // Look at the first valid day of the week
      const day = week.days.find((d) => d !== null);
      if (day) {
        const d = new Date(day.timestamp);
        const m = d.getMonth();
        if (m !== lastMonth) {
          labels.push({
            name: d.toLocaleString("default", { month: "short" }),
            weekIndex: week.weekIndex,
          });
          lastMonth = m;
        }
      }
    }
    return labels;
  });

  function cellColor(level: number): string {
    switch (level) {
      case 1:
        return "bg-accent/30 hover:ring-1 hover:ring-accent";
      case 2:
        return "bg-accent/55 hover:ring-1 hover:ring-accent";
      case 3:
        return "bg-accent/80 hover:ring-1 hover:ring-accent";
      case 4:
        return "bg-accent hover:ring-1 hover:ring-onAccent";
      default:
        return "bg-surfaceHover hover:bg-border/60";
    }
  }

  function handleDayClick(day: HeatmapDay) {
    if (day.count === 0) return;
    // `date:` is a first-class filter prefix (parseQuery + CommitFilter).
    filterStore.setSearch(`date:${day.date}`);
    repoStore.setActiveTab("history");
  }

  function describeDay(day: HeatmapDay): string {
    return `${day.date}: ${day.count} commit${day.count === 1 ? "" : "s"} (+${day.additions} / -${day.deletions})`;
  }

  function handleDayKey(day: HeatmapDay, cell: GridCell, event: KeyboardEvent) {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      handleDayClick(day);
      return;
    }
    const next = nextGridCell(cell, dayNames.length, weeks.length, event);
    if (!next) return;
    event.preventDefault();
    focusGridCell(gridEl, next);
  }
</script>

<div class="gp-card p-4 flex flex-col gap-3">
  <div class="flex items-center justify-between gap-3">
    <div class="flex items-center gap-2">
      <Activity size={15} class="text-accent shrink-0" />
      <span class="text-xs font-semibold text-textPrimary">Contribution calendar</span>
      <span class="text-meta text-textMuted">(Past 53 weeks)</span>
    </div>

    <SettingSegment
      ariaLabel="Calendar measure"
      options={[
        { value: "count", label: "Commits" },
        { value: "churn", label: "Lines changed" },
      ]}
      value={mode}
      onselect={(next) => (mode = next)}
    />
  </div>

  <!-- Heatmap Calendar Grid -->
  <div class="overflow-x-auto pb-1 select-none">
    <div class="inline-flex flex-col gap-1 min-w-[720px]">
      <!-- Month headers: visual only, every day cell is named by its full date -->
      <div class="flex text-micro text-textMuted h-4 relative" aria-hidden="true">
        <div class="w-6 shrink-0"></div>
        <div class="flex-1 flex relative">
          {#each monthLabels as month}
            <span
              class="absolute truncate"
              style="left: {month.weekIndex * 13.5}px;"
            >
              {month.name}
            </span>
          {/each}
        </div>
      </div>

      <!-- 7 rows x 53 columns -->
      <div
        bind:this={gridEl}
        role="grid"
        aria-label="Contribution calendar"
        class="flex flex-col gap-[3px]"
      >
        {#each dayNames as dayName, dIdx (dIdx)}
          <div role="row" class="flex gap-1">
            <!-- Every other day is labelled on screen; all seven are named. -->
            <div
              role="rowheader"
              class="w-6 h-[10.5px] flex items-center text-micro text-textMuted shrink-0"
            >
              <span class={dIdx % 2 === 0 ? "" : "sr-only"}>{dayName}</span>
            </div>
            <div class="flex gap-[3px] flex-1">
              {#each weeks as week, wIdx (week.weekIndex)}
                {@const day = week.days[dIdx]}
                {#if day}
                  <!-- Justified: interactive calendar cell navigates to history on click -->
                  <!-- svelte-ignore a11y_click_events_have_key_events -->
                  <div
                    role="gridcell"
                    tabindex={tabCell.row === dIdx && tabCell.col === wIdx ? 0 : -1}
                    data-grid-row={dIdx}
                    data-grid-col={wIdx}
                    aria-label={describeDay(day)}
                    onclick={() => handleDayClick(day)}
                    onkeydown={(e) => handleDayKey(day, { row: dIdx, col: wIdx }, e)}
                    onfocus={() => {
                      focusedCell = { row: dIdx, col: wIdx };
                      hoveredDay = day;
                    }}
                    onblur={() => (hoveredDay = null)}
                    onmouseenter={() => (hoveredDay = day)}
                    onmouseleave={() => (hoveredDay = null)}
                    class="w-[10.5px] h-[10.5px] rounded-xs transition-colors duration-(--gp-dur-instant) ease-(--gp-ease-effect) cursor-pointer {cellColor(day.level)}"
                    title={describeDay(day)}
                  ></div>
                {:else}
                  <div role="gridcell" class="w-[10.5px] h-[10.5px]"></div>
                {/if}
              {/each}
            </div>
          </div>
        {/each}
      </div>
    </div>
  </div>

  <!-- Footer Info & Legend -->
  <div class="flex items-center justify-between gap-3 text-meta text-textMuted pt-1">
    <div class="min-h-4 text-textPrimary">
      {#if hoveredDay}
        <span class="font-medium text-textPrimary">{hoveredDay.date}</span>:
        <span class="text-accent font-medium">{hoveredDay.count} commit{hoveredDay.count === 1 ? '' : 's'}</span>
        {#if hoveredDay.churn > 0}
          <span class="text-micro text-textMuted ml-1">
            (<span class="text-ok font-mono">+{hoveredDay.additions}</span> /
            <span class="text-danger font-mono">-{hoveredDay.deletions}</span>)
          </span>
        {/if}
        {#if hoveredDay.count > 0}
          <span class="text-micro text-accent ml-2">Click to view in the graph</span>
        {/if}
      {:else}
        <span>Hover a day for details. Click it to filter the graph.</span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 text-micro">
      <span>Less</span>
      <span class="w-2.5 h-2.5 rounded-xs bg-surfaceHover border border-edgeSoft"></span>
      <span class="w-2.5 h-2.5 rounded-xs bg-accent/30"></span>
      <span class="w-2.5 h-2.5 rounded-xs bg-accent/55"></span>
      <span class="w-2.5 h-2.5 rounded-xs bg-accent/80"></span>
      <span class="w-2.5 h-2.5 rounded-xs bg-accent"></span>
      <span>More</span>
    </div>
  </div>
</div>
