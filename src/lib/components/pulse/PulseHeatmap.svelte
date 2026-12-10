<script lang="ts">
  import { computeHeatmap } from "../../pulse/metrics";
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
  let range = $state<"53w" | "13w">("53w");
  let hoveredDay = $state<HeatmapDay | null>(null);

  const weeksCount = $derived(range === "53w" ? 53 : 13);
  const weeks = $derived(computeHeatmap(commits, weeksCount, now, mode));
  const gridMinWidth = $derived((weeks.length + 1) * 28);
  const weekdayLabels = ["Sun", "", "Tue", "", "Thu", "", "Sat"] as const;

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

  function handleDayKey(day: HeatmapDay, event: KeyboardEvent) {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      handleDayClick(day);
    }
  }
</script>

<div class="gp-card p-4 flex flex-col gap-3">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div class="flex items-center gap-2">
      <Activity size={15} class="text-accent shrink-0" />
      <span class="text-xs font-semibold text-textPrimary">Contribution calendar</span>
      <span class="text-meta text-textMuted">
        {range === "53w" ? "(Past 53 weeks)" : "(Past 13 weeks)"}
      </span>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <SettingSegment
        ariaLabel="Calendar range"
        options={[
          { value: "53w", label: "53 weeks" },
          { value: "13w", label: "13 weeks" },
        ]}
        value={range}
        onselect={(next) => (range = next)}
      />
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
  </div>

  <!-- Heatmap Calendar Grid -->
  <div class="overflow-x-auto pb-1 select-none">
    <div class="inline-flex flex-col gap-1" style="min-width: {gridMinWidth}px;">
      <!-- Month headers -->
      <div class="flex text-micro text-textMuted h-4 relative">
        <div class="w-6 shrink-0"></div>
        <div class="flex-1 flex relative">
          {#each monthLabels as month}
            <span
              class="absolute truncate"
              style="left: {month.weekIndex * 28}px;"
            >
              {month.name}
            </span>
          {/each}
        </div>
      </div>

      <!-- 7 rows x weeksCount columns -->
      <div class="flex gap-1">
        <!-- Day labels column -->
        <div class="flex flex-col gap-1 text-micro text-textMuted w-6 shrink-0">
          {#each weekdayLabels as label, idx (idx)}
            <span class="h-6 flex items-center">{label}</span>
          {/each}
        </div>

        <!-- Weeks -->
        <div class="flex gap-1 flex-1">
          {#each weeks as week (week.weekIndex)}
            <div class="flex flex-col gap-1">
              {#each week.days as day, dIdx (dIdx)}
                {#if day}
                  <button
                    type="button"
                    onclick={() => handleDayClick(day)}
                    onkeydown={(e) => handleDayKey(day, e)}
                    onmouseenter={() => (hoveredDay = day)}
                    onmouseleave={() => (hoveredDay = null)}
                    onfocus={() => (hoveredDay = day)}
                    onblur={() => (hoveredDay = null)}
                    aria-label="{day.date}: {day.count} commit{day.count === 1 ? '' : 's'} (+{day.additions} / -{day.deletions})"
                    class="w-6 h-6 rounded-xs transition-colors duration-(--gp-dur-instant) ease-(--gp-ease-effect) cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {cellColor(day.level)}"
                    title="{day.date}: {day.count} commit{day.count === 1 ? '' : 's'} (+{day.additions} / -{day.deletions})"
                  ></button>
                {:else}
                  <div class="w-6 h-6" aria-hidden="true"></div>
                {/if}
              {/each}
            </div>
          {/each}
        </div>
      </div>
    </div>
  </div>

  <!-- Footer Info & Legend -->
  <div class="flex flex-wrap items-center justify-between gap-3 text-meta text-textMuted pt-1">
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
        {#if range === "53w"}
          <span class="text-micro text-textMuted ml-2">Scroll horizontally to view all 53 weeks.</span>
        {/if}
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
