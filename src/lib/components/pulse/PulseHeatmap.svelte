<script lang="ts">
  import { computeHeatmap } from "../../pulse/metrics";
  import type { HeatmapDay, HeatmapWeek, PulseCommitSummary } from "../../pulse/types";
  import { repoStore } from "../../stores/repoStore";
  import { filterStore } from "../../stores/filterStore";
  import {
    clampGridCell,
    focusGridCell,
    gridCellProps,
    gridColumnHeaderProps,
    gridProps,
    gridRowHeaderProps,
    gridRowProps,
    nextGridCell,
    type GridCoord,
  } from "../../dom/dataGrid";
  import SettingSegment from "../SettingSegment.svelte";
  import { Activity } from "@lucide/svelte";

  let {
    commits = [],
    now = Date.now(),
  }: {
    commits: readonly PulseCommitSummary[];
    now?: number;
  } = $props();

  const dayNames = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
  const visibleDayRows = new Set([0, 2, 4, 6]);

  let mode = $state<"count" | "churn">("count");
  let hoveredCoord = $state<GridCoord | null>(null);
  let focusedCoord = $state<GridCoord | null>(null);
  let gridEl = $state<HTMLDivElement | null>(null);
  let activeCell = $state<GridCoord>({ row: 0, col: 0 });

  const weeks = $derived(computeHeatmap(commits, 53, now, mode));

  // Determine month labels across the top, keyed by weekIndex
  const monthByWeek = $derived.by(() => {
    const labels = new Map<number, string>();
    let lastMonth = -1;

    for (const week of weeks) {
      // Look at the first valid day of the week
      const day = week.days.find((d) => d !== null);
      if (day) {
        const d = new Date(day.timestamp);
        const m = d.getMonth();
        if (m !== lastMonth) {
          labels.set(week.weekIndex, d.toLocaleString("default", { month: "short" }));
          lastMonth = m;
        }
      }
    }
    return labels;
  });

  function isDayAvailable(row: number, col: number): boolean {
    return Boolean(weeks[col]?.days[row]);
  }

  const resolvedActive = $derived(
    clampGridCell(activeCell, dayNames.length, weeks.length, isDayAvailable),
  );

  // Derive the footer day from current `weeks` so refreshes/filter changes
  // update counts immediately, and keep pointer hover separate from keyboard
  // focus so leaving a hovered cell restores the focused cell's details.
  const displayedDay = $derived.by<HeatmapDay | null>(() => {
    const coord = hoveredCoord ?? focusedCoord;
    if (!coord) return null;
    return weeks[coord.col]?.days[coord.row] ?? null;
  });

  function weekHeaderLabel(week: HeatmapWeek): string {
    const firstDay = week.days.find((d) => d !== null);
    return firstDay ? `Week of ${firstDay.date}` : `Week ${week.weekIndex + 1}`;
  }

  function dayAriaLabel(day: HeatmapDay): string {
    const commitsText = `${day.count} commit${day.count === 1 ? "" : "s"}`;
    return day.churn > 0
      ? `${day.date}: ${commitsText} (+${day.additions} / -${day.deletions})`
      : `${day.date}: ${commitsText}`;
  }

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

  function handleDayKey(day: HeatmapDay, row: number, col: number, event: KeyboardEvent) {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      handleDayClick(day);
      return;
    }
    const next = nextGridCell({ row, col }, dayNames.length, weeks.length, event.key, {
      ctrlKey: event.ctrlKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
      isAvailable: isDayAvailable,
    });
    if (!next) return;
    event.preventDefault();
    activeCell = next;
    focusGridCell(gridEl, next.row, next.col);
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
    <div
      bind:this={gridEl}
      {...gridProps("Contribution calendar", dayNames.length + 1, weeks.length + 1)}
      role="grid"
      class="inline-flex flex-col gap-[3px] min-w-[720px]"
    >
      <!-- Month headers row -->
      <div
        {...gridRowProps(1)}
        role="row"
        class="flex items-center gap-[3px] text-micro text-textMuted h-4 mb-[1px]"
      >
        <div
          {...gridColumnHeaderProps(1)}
          role="columnheader"
          class="w-6 mr-[1px] shrink-0"
        >
          <span class="sr-only">Day</span>
        </div>
        {#each weeks as week, wIdx (week.weekIndex)}
          {@const monthName = monthByWeek.get(week.weekIndex)}
          <div
            {...gridColumnHeaderProps(wIdx + 2)}
            role="columnheader"
            class="w-[10.5px] h-4 shrink-0 relative"
          >
            <span class="sr-only">{weekHeaderLabel(week)}</span>
            {#if monthName}
              <span
                aria-hidden="true"
                class="absolute left-0 top-0 whitespace-nowrap leading-4 pointer-events-none"
              >
                {monthName}
              </span>
            {/if}
          </div>
        {/each}
      </div>

      <!-- 7 day-of-week rows x 53 week columns -->
      {#each dayNames as dayName, dayIdx (dayIdx)}
        <div
          {...gridRowProps(dayIdx + 2)}
          role="row"
          class="flex items-center gap-[3px]"
        >
          <div
            {...gridRowHeaderProps(1)}
            role="rowheader"
            class="w-6 mr-[1px] h-[10.5px] leading-[10.5px] text-micro text-textMuted shrink-0"
          >
            {#if visibleDayRows.has(dayIdx)}
              {dayName}
            {:else}
              <span class="sr-only">{dayName}</span>
            {/if}
          </div>

          {#each weeks as week, wIdx (week.weekIndex)}
            {@const day = week.days[dayIdx]}
            {#if day}
              {@const isActive = resolvedActive?.row === dayIdx && resolvedActive?.col === wIdx}
              <!-- Justified: interactive calendar cell navigates to history on click -->
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <div
                {...gridCellProps(dayIdx, wIdx, isActive, dayAriaLabel(day))}
                role="gridcell"
                onclick={() => handleDayClick(day)}
                onkeydown={(e) => handleDayKey(day, dayIdx, wIdx, e)}
                onfocus={() => {
                  activeCell = { row: dayIdx, col: wIdx };
                  focusedCoord = { row: dayIdx, col: wIdx };
                }}
                onblur={() => {
                  if (focusedCoord?.row === dayIdx && focusedCoord?.col === wIdx) {
                    focusedCoord = null;
                  }
                }}
                onmouseenter={() => (hoveredCoord = { row: dayIdx, col: wIdx })}
                onmouseleave={() => {
                  if (hoveredCoord?.row === dayIdx && hoveredCoord?.col === wIdx) {
                    hoveredCoord = null;
                  }
                }}
                class="w-[10.5px] h-[10.5px] shrink-0 rounded-xs transition-colors duration-(--gp-dur-instant) ease-(--gp-ease-effect) cursor-pointer focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-accent {cellColor(day.level)}"
                title="{day.date}: {day.count} commit{day.count === 1 ? '' : 's'} (+{day.additions} / -{day.deletions})"
              ></div>
            {:else}
              <div class="w-[10.5px] h-[10.5px] shrink-0" aria-hidden="true"></div>
            {/if}
          {/each}
        </div>
      {/each}
    </div>
  </div>

  <!-- Footer Info & Legend -->
  <div class="flex items-center justify-between gap-3 text-meta text-textMuted pt-1">
    <div class="min-h-4 text-textPrimary">
      {#if displayedDay}
        <span class="font-medium text-textPrimary">{displayedDay.date}</span>:
        <span class="text-accent font-medium">{displayedDay.count} commit{displayedDay.count === 1 ? '' : 's'}</span>
        {#if displayedDay.churn > 0}
          <span class="text-micro text-textMuted ml-1">
            (<span class="text-ok font-mono">+{displayedDay.additions}</span> /
            <span class="text-danger font-mono">-{displayedDay.deletions}</span>)
          </span>
        {/if}
        {#if displayedDay.count > 0}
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
