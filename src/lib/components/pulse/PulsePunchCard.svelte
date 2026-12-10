<script lang="ts">
  import { computePunchCard } from "../../pulse/metrics";
  import type { PulseCommitSummary, PunchCardCell } from "../../pulse/types";
  import { Clock, Moon, ShieldCheck } from "@lucide/svelte";

  let {
    commits = [],
    scoped = false,
  }: {
    commits: readonly PulseCommitSummary[];
    scoped?: boolean;
  } = $props();

  const punch = $derived(computePunchCard(commits));
  let hoveredCell = $state<PunchCardCell | null>(null);
  let gridEl = $state<HTMLDivElement | undefined>(undefined);
  let activeRow = $state(0);
  let activeCol = $state(0);

  const dayNames = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
  const hourLabels = [0, 3, 6, 9, 12, 15, 18, 21];

  function formatHour(h: number): string {
    if (h === 0) return "12am";
    if (h === 12) return "12pm";
    return h < 12 ? `${h}am` : `${h - 12}pm`;
  }

  function focusGridCell(row: number, col: number) {
    activeRow = row;
    activeCol = col;
    const el = gridEl?.querySelector<HTMLElement>(`[data-grid-row="${row}"][data-grid-col="${col}"]`);
    el?.focus();
  }

  function handleCellKey(row: number, col: number, event: KeyboardEvent) {
    let nextRow = row;
    let nextCol = col;
    if (event.key === "ArrowRight") nextCol = Math.min(23, col + 1);
    else if (event.key === "ArrowLeft") nextCol = Math.max(0, col - 1);
    else if (event.key === "ArrowDown") nextRow = Math.min(dayNames.length - 1, row + 1);
    else if (event.key === "ArrowUp") nextRow = Math.max(0, row - 1);
    else if (event.key === "Home") nextCol = 0;
    else if (event.key === "End") nextCol = 23;
    else return;
    if (nextRow !== row || nextCol !== col) {
      event.preventDefault();
      focusGridCell(nextRow, nextCol);
    }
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
    <div class="inline-flex flex-col gap-1 min-w-[620px]">
      <!-- Hour header labels -->
      <div class="flex text-micro text-textMuted h-4">
        <div class="w-8 shrink-0"></div>
        <div class="flex-1 grid grid-cols-24 text-center">
          {#each Array(24) as _, h}
            <span class="truncate {hourLabels.includes(h) ? 'font-medium text-textPrimary' : 'text-transparent'}">
              {formatHour(h)}
            </span>
          {/each}
        </div>
      </div>

      <!-- 7 day rows -->
      <div
        bind:this={gridEl}
        role="grid"
        aria-label="Commit punch card"
        class="flex flex-col gap-1.5"
      >
        {#each dayNames as dayName, dayIdx}
          <div role="row" class="flex items-center gap-2">
            <span role="rowheader" class="w-8 text-micro font-medium text-textMuted text-right shrink-0">{dayName}</span>
            <div role="none" class="flex-1 grid grid-cols-24 gap-1 items-center h-5">
              {#each Array(24) as _, h}
                {@const cell = punch.cells.find((c) => c.dayOfWeek === dayIdx && c.hour === h)}
                {@const count = cell?.count ?? 0}
                {@const radius = punch.maxCount > 0 ? Math.max(3, Math.round((count / punch.maxCount) * 14)) : 3}
                {@const isStandard = dayIdx >= 1 && dayIdx <= 5 && h >= 9 && h < 18}
                {@const isTabStop = activeRow === dayIdx && activeCol === h}

                <div
                  role="gridcell"
                  tabindex={isTabStop ? 0 : -1}
                  data-grid-row={dayIdx}
                  data-grid-col={h}
                  aria-label={`${dayName} at ${formatHour(h)}: ${count} commit${count === 1 ? "" : "s"}`}
                  onclick={() => {
                    activeRow = dayIdx;
                    activeCol = h;
                  }}
                  onkeydown={(e) => handleCellKey(dayIdx, h, e)}
                  onfocus={() => {
                    activeRow = dayIdx;
                    activeCol = h;
                    hoveredCell = cell ?? null;
                  }}
                  onblur={() => (hoveredCell = null)}
                  onmouseenter={() => (hoveredCell = cell ?? null)}
                  onmouseleave={() => (hoveredCell = null)}
                  class="flex items-center justify-center h-5 w-full cursor-pointer group focus-visible:outline-hidden focus-visible:ring-1 focus-visible:ring-accent rounded-xs"
                >
                  {#if count > 0}
                    <div
                      aria-hidden="true"
                      class="rounded-full bg-accent transition-transform group-hover:scale-125 group-hover:ring-2 group-hover:ring-accent/40"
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
          </div>
        {/each}
      </div>
    </div>
  </div>

  <!-- Footer Info & Privacy notice -->
  <div class="gp-separator" aria-hidden="true"></div>
  <div class="flex items-center justify-between text-meta text-textMuted">
    <div>
      {#if hoveredCell && hoveredCell.count > 0}
        <span class="font-medium text-textPrimary">{dayNames[hoveredCell.dayOfWeek]} at {formatHour(hoveredCell.hour)}</span>:
        <span class="text-accent font-medium">{hoveredCell.count} commit{hoveredCell.count === 1 ? '' : 's'}</span>
        {#if hoveredCell.churn > 0}
          <span class="text-micro text-textMuted ml-1">({hoveredCell.churn.toLocaleString()} lines churned)</span>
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
