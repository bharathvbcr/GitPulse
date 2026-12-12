<script lang="ts">
  import { computePunchCard } from "../../pulse/metrics";
  import type { PulseCommitSummary, PunchCardCell } from "../../pulse/types";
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
  import { Clock, Moon, ShieldCheck } from "@lucide/svelte";

  let {
    commits = [],
    scoped = false,
  }: {
    commits: readonly PulseCommitSummary[];
    scoped?: boolean;
  } = $props();

  const punch = $derived(computePunchCard(commits));
  let hoveredCoord = $state<GridCoord | null>(null);
  let focusedCoord = $state<GridCoord | null>(null);
  let gridEl = $state<HTMLDivElement | null>(null);
  let activeCell = $state<GridCoord>({ row: 0, col: 0 });

  const dayNames = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;
  const hourLabels = [0, 3, 6, 9, 12, 15, 18, 21];

  const resolvedActive = $derived(clampGridCell(activeCell, dayNames.length, 24));

  function lookupCell(dayIdx: number, hour: number): PunchCardCell | undefined {
    const indexed = punch.cells[dayIdx * 24 + hour];
    if (indexed && indexed.dayOfWeek === dayIdx && indexed.hour === hour) {
      return indexed;
    }
    return punch.cells.find((c) => c.dayOfWeek === dayIdx && c.hour === hour);
  }

  // Derive the footer cell from current `punch` metrics so refreshes/filter
  // changes update counts immediately, and keep pointer hover separate from
  // keyboard focus so leaving a hovered cell restores the focused cell.
  const displayedCell = $derived.by<PunchCardCell | null>(() => {
    const coord = hoveredCoord ?? focusedCoord;
    if (!coord) return null;
    return (
      lookupCell(coord.row, coord.col) ?? {
        dayOfWeek: coord.row,
        hour: coord.col,
        count: 0,
        churn: 0,
      }
    );
  });

  function formatHour(h: number): string {
    if (h === 0) return "12am";
    if (h === 12) return "12pm";
    return h < 12 ? `${h}am` : `${h - 12}pm`;
  }

  function cellAriaLabel(dayIdx: number, hour: number, cell: PunchCardCell | undefined): string {
    const count = cell?.count ?? 0;
    const churn = cell?.churn ?? 0;
    const base = `${dayNames[dayIdx]} at ${formatHour(hour)}: ${count} commit${count === 1 ? "" : "s"}`;
    return churn > 0 ? `${base}, ${churn.toLocaleString()} lines churned` : base;
  }

  function handleCellKey(row: number, col: number, event: KeyboardEvent) {
    const next = nextGridCell({ row, col }, dayNames.length, 24, event.key, {
      ctrlKey: event.ctrlKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
    });
    if (!next) return;
    event.preventDefault();
    activeCell = next;
    focusGridCell(gridEl, next.row, next.col);
  }
</script>

<div class="gp-card p-4 flex flex-col gap-3.5">
  <div class="flex items-center justify-between gap-3">
    <div class="flex items-center gap-2">
      <Clock size={15} class="text-accent shrink-0" />
      <span class="text-xs font-semibold text-textPrimary">Commit punch card</span>
      <span class="text-meta text-textMuted">(day of week by hour of day)</span>
    </div>

    <!-- After-hours share. Not a broken-streak treatment. -->
    <div
      class="gp-chip"
      data-kind="label"
      data-tone={punch.afterHoursPercentage > 40 ? "warn" : "neutral"}
      title={scoped
        ? "Commits outside Mon–Fri 09:00–18:00 local time. Filtered to the selected author. Never sent off-device."
        : "Commits outside Mon–Fri 09:00–18:00 local time. Repository-wide — every author on every local and remote branch. Never sent off-device."}
    >
      <Moon size={12} class="shrink-0" />
      <span>{punch.afterHoursPercentage}% after hours</span>
    </div>
  </div>

  <!-- 24-hour grid -->
  <div class="overflow-x-auto pb-1 select-none">
    <div
      bind:this={gridEl}
      {...gridProps("Commit punch card", dayNames.length + 1, 25)}
      role="grid"
      class="inline-flex flex-col gap-1.5 min-w-[620px] w-full"
    >
      <!-- Hour header row -->
      <div
        {...gridRowProps(1)}
        role="row"
        class="grid items-center gap-x-1 text-micro text-textMuted h-4"
        style="grid-template-columns: 2.25rem repeat(24, minmax(0, 1fr));"
      >
        <div {...gridColumnHeaderProps(1)} role="columnheader">
          <span class="sr-only">Day</span>
        </div>
        {#each Array(24) as _, h (h)}
          <div
            {...gridColumnHeaderProps(h + 2)}
            role="columnheader"
            class="text-center truncate {hourLabels.includes(h) ? 'font-medium text-textPrimary' : 'text-transparent'}"
          >
            {formatHour(h)}
          </div>
        {/each}
      </div>

      <!-- 7 day rows -->
      {#each dayNames as dayName, dayIdx (dayIdx)}
        <div
          {...gridRowProps(dayIdx + 2)}
          role="row"
          class="grid items-center gap-x-1 h-5"
          style="grid-template-columns: 2.25rem repeat(24, minmax(0, 1fr));"
        >
          <div
            {...gridRowHeaderProps(1)}
            role="rowheader"
            class="pr-1 text-micro font-medium text-textMuted text-right"
          >
            {dayName}
          </div>
          {#each Array(24) as _, h (h)}
            {@const cell = lookupCell(dayIdx, h)}
            {@const count = cell?.count ?? 0}
            {@const radius = punch.maxCount > 0 ? Math.max(3, Math.round((count / punch.maxCount) * 14)) : 3}
            {@const isStandard = dayIdx >= 1 && dayIdx <= 5 && h >= 9 && h < 18}
            {@const isActive = resolvedActive?.row === dayIdx && resolvedActive?.col === h}

            <div
              {...gridCellProps(dayIdx, h, isActive, cellAriaLabel(dayIdx, h, cell))}
              role="gridcell"
              onkeydown={(e) => handleCellKey(dayIdx, h, e)}
              onfocus={() => {
                activeCell = { row: dayIdx, col: h };
                focusedCoord = { row: dayIdx, col: h };
              }}
              onblur={() => {
                if (focusedCoord?.row === dayIdx && focusedCoord?.col === h) {
                  focusedCoord = null;
                }
              }}
              onmouseenter={() => (hoveredCoord = { row: dayIdx, col: h })}
              onmouseleave={() => {
                if (hoveredCoord?.row === dayIdx && hoveredCoord?.col === h) {
                  hoveredCoord = null;
                }
              }}
              class="flex items-center justify-center h-5 w-full rounded-xs cursor-pointer group focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-accent"
            >
              {#if count > 0}
                <div
                  aria-hidden="true"
                  class="rounded-full bg-accent transition-transform group-hover:scale-125 group-hover:ring-2 group-hover:ring-accent/40 group-focus-visible:scale-125 group-focus-visible:ring-2 group-focus-visible:ring-accent/40"
                  style="width: {radius}px; height: {radius}px; opacity: {0.3 + 0.7 * (count / punch.maxCount)};"
                ></div>
              {:else}
                <div
                  aria-hidden="true"
                  class="w-1 h-1 rounded-full {isStandard ? 'bg-border/60' : 'bg-border/30'}"
                ></div>
              {/if}
            </div>
          {/each}
        </div>
      {/each}
    </div>
  </div>

  <!-- Footer Info & Privacy notice -->
  <div class="gp-separator" aria-hidden="true"></div>
  <div class="flex items-center justify-between text-meta text-textMuted">
    <div>
      {#if displayedCell}
        <span class="font-medium text-textPrimary">{dayNames[displayedCell.dayOfWeek]} at {formatHour(displayedCell.hour)}</span>:
        <span class="text-accent font-medium">{displayedCell.count} commit{displayedCell.count === 1 ? '' : 's'}</span>
        {#if displayedCell.churn > 0}
          <span class="text-micro text-textMuted ml-1">({displayedCell.churn.toLocaleString()} lines churned)</span>
        {/if}
      {:else}
        <span>Dot size corresponds to commit frequency for each hour slot</span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 text-micro text-textMuted">
      <ShieldCheck size={12} class="text-accent shrink-0" />
      <span>{scoped ? "Selected author, local time" : "All authors, local time"}; never leaves your machine</span>
    </div>
  </div>
</div>
