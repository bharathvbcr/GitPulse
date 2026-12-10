<script lang="ts">
  import { computePunchCard } from "../../pulse/metrics";
  import {
    PULSE_DAYS,
    formatPunchCardCellLabel,
    formatPunchCardHour,
  } from "../../pulse/matrixA11y";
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

  const hours = Array.from({ length: 24 }, (_, h) => h);
  const visibleHours = new Set([0, 3, 6, 9, 12, 15, 18, 21]);

  const cellBySlot = $derived.by(() => {
    const map = new Map<string, PunchCardCell>();
    for (const cell of punch.cells) {
      map.set(`${cell.dayOfWeek}:${cell.hour}`, cell);
    }
    return map;
  });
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

  <!-- 24-hour semantic data table -->
  <div class="overflow-x-auto pb-1 select-none">
    <table class="w-full min-w-[620px] table-fixed border-separate border-spacing-x-1 border-spacing-y-1.5">
      <caption class="sr-only">
        Commit punch card by day of week and hour of day ({scoped ? "selected author, local time" : "all authors, local time"})
      </caption>
      <colgroup>
        <col class="w-8" />
        {#each hours as h (h)}
          <col />
        {/each}
      </colgroup>
      <thead>
        <tr>
          <th scope="col" class="relative w-8 p-0">
            <span class="sr-only">Day</span>
          </th>
          {#each hours as h (h)}
            <th
              scope="col"
              class="relative p-0 pb-1 text-center text-micro font-medium text-textPrimary whitespace-nowrap"
            >
              {#if visibleHours.has(h)}
                {formatPunchCardHour(h)}
              {:else}
                <span class="sr-only">{formatPunchCardHour(h)}</span>
              {/if}
            </th>
          {/each}
        </tr>
      </thead>
      <tbody>
        {#each PULSE_DAYS as day (day.dayIndex)}
          <tr>
            <th
              scope="row"
              class="relative w-8 p-0 pr-2 text-right text-micro font-medium text-textMuted align-middle"
            >
              <span aria-hidden="true">{day.shortLabel}</span>
              <span class="sr-only">{day.fullLabel}</span>
            </th>
            {#each hours as h (h)}
              {@const cell = cellBySlot.get(`${day.dayIndex}:${h}`)}
              {@const count = cell?.count ?? 0}
              {@const radius = punch.maxCount > 0 ? Math.max(3, Math.round((count / punch.maxCount) * 14)) : 3}
              {@const isStandard = day.dayIndex >= 1 && day.dayIndex <= 5 && h >= 9 && h < 18}

              <td
                class="relative h-5 p-0 align-middle"
                onmouseenter={() => (hoveredCell = cell ?? null)}
                onmouseleave={() => {
                  if (hoveredCell === cell) hoveredCell = null;
                }}
              >
                <div
                  aria-hidden="true"
                  class="flex items-center justify-center h-5 w-full group"
                >
                  {#if count > 0}
                    <div
                      class="rounded-full bg-accent transition-transform group-hover:scale-125 group-hover:ring-2 group-hover:ring-accent/40"
                      style="width: {radius}px; height: {radius}px; opacity: {0.3 + 0.7 * (count / punch.maxCount)};"
                    ></div>
                  {:else}
                    <div
                      class="w-1 h-1 rounded-full {isStandard ? 'bg-border/60' : 'bg-border/30'}"
                    ></div>
                  {/if}
                </div>
                <span class="sr-only">{formatPunchCardCellLabel(cell)}</span>
              </td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>

  <!-- Footer Info & Privacy notice -->
  <div class="gp-separator" aria-hidden="true"></div>
  <div class="flex items-center justify-between text-meta text-textMuted">
    <div>
      {#if hoveredCell && hoveredCell.count > 0}
        <span class="font-medium text-textPrimary">{PULSE_DAYS[hoveredCell.dayOfWeek].shortLabel} at {formatPunchCardHour(hoveredCell.hour)}</span>:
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
