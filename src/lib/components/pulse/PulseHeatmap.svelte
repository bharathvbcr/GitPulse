<script lang="ts">
  import { computeHeatmap } from "../../pulse/metrics";
  import {
    computeHeatmapMonthSpans,
    formatHeatmapDayLabel,
    transposeHeatmapWeeks,
  } from "../../pulse/matrixA11y";
  import type { HeatmapDay, PulseCommitSummary } from "../../pulse/types";
  import { repoStore } from "../../stores/repoStore";
  import { filterStore } from "../../stores/filterStore";
  import SettingSegment from "../SettingSegment.svelte";
  import { Activity } from "@lucide/svelte";

  let {
    commits = [],
    now = Date.now(),
  }: {
    commits: readonly PulseCommitSummary[];
    now?: number;
  } = $props();

  let mode = $state<"count" | "churn">("count");
  let hoveredDay = $state<HeatmapDay | null>(null);

  const weeks = $derived(computeHeatmap(commits, 53, now, mode));
  const heatmapRows = $derived(transposeHeatmapWeeks(weeks));
  const monthSpans = $derived(computeHeatmapMonthSpans(weeks));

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

  <!-- Heatmap Calendar Table -->
  <div class="overflow-x-auto pb-1 select-none">
    <table class="border-separate border-spacing-[3px] table-fixed min-w-[720px]">
      <caption class="sr-only">
        Contribution calendar over the past 53 weeks by {mode === "count" ? "commit count" : "lines changed"}
      </caption>
      <colgroup>
        <col class="w-7" />
        {#each weeks as week (week.weekIndex)}
          <col class="w-[10.5px]" />
        {/each}
      </colgroup>
      <thead>
        <tr>
          <th scope="col" class="relative w-7 p-0">
            <span class="sr-only">Day</span>
          </th>
          {#each monthSpans as month (`${month.startWeekIndex}-${month.name}`)}
            <th
              scope="col"
              colspan={month.colSpan}
              class="relative p-0 pb-1 text-left text-micro font-normal text-textMuted whitespace-nowrap overflow-visible"
            >
              {#if month.colSpan >= 2}
                <span aria-hidden="true">{month.name}</span>
                <span class="sr-only">{month.fullName}</span>
              {:else}
                <span class="sr-only">{month.fullName}</span>
              {/if}
            </th>
          {/each}
        </tr>
      </thead>
      <tbody>
        {#each heatmapRows as row (row.dayIndex)}
          <tr>
            <th
              scope="row"
              class="relative w-7 p-0 pr-1 text-left text-micro font-normal text-textMuted leading-none align-middle"
            >
              {#if row.showVisibleLabel}
                <span aria-hidden="true">{row.shortLabel}</span>
                <span class="sr-only">{row.fullLabel}</span>
              {:else}
                <span class="sr-only">{row.fullLabel}</span>
              {/if}
            </th>
            {#each row.days as day, wIdx (wIdx)}
              <td
                class="relative w-[10.5px] h-[10.5px] p-0 align-middle"
                onmouseenter={() => (hoveredDay = day)}
                onmouseleave={() => {
                  if (hoveredDay?.date === day?.date) hoveredDay = null;
                }}
              >
                {#if day && day.count > 0}
                  <button
                    type="button"
                    onclick={() => handleDayClick(day)}
                    onfocus={() => (hoveredDay = day)}
                    onblur={() => {
                      if (hoveredDay?.date === day.date) hoveredDay = null;
                    }}
                    aria-label={formatHeatmapDayLabel(day, true)}
                    title={formatHeatmapDayLabel(day)}
                    class="block w-[10.5px] h-[10.5px] p-0 border-0 rounded-xs transition-colors duration-(--gp-dur-instant) ease-(--gp-ease-effect) cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent {cellColor(day.level)}"
                  ></button>
                {:else if day}
                  <span
                    class="block w-[10.5px] h-[10.5px] rounded-xs transition-colors duration-(--gp-dur-instant) ease-(--gp-ease-effect) {cellColor(day.level)}"
                    title={formatHeatmapDayLabel(day)}
                  >
                    <span class="sr-only">{formatHeatmapDayLabel(day)}</span>
                  </span>
                {:else}
                  <span class="block w-[10.5px] h-[10.5px]" aria-hidden="true"></span>
                {/if}
              </td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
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
