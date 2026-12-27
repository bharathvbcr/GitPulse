<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { DeadlineDay } from "../../work/dashboard";

  /** Deadlines on each of the next days: a column per day, today first. */
  let { days, partial = false }: { days: readonly DeadlineDay[]; partial?: boolean } = $props();

  const peak = $derived(Math.max(1, ...days.map((day) => day.count)));
  const due = $derived(days.filter((day) => day.count > 0));
  const dayName = (at: number) => new Date(at).toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
  const tasks = (count: number) => `${count} ${count === 1 ? "task" : "tasks"} due`;
  const none = $derived(partial ? "nothing due among the tasks read" : "nothing due");
  const summary = $derived(
    due.length === 0
      ? `No deadlines in the next ${days.length} days${partial ? " among the tasks read" : ""}`
      : `Deadlines in the next ${days.length} days${partial ? ", from a partial list" : ""}: ${due.map((day) => `${dayName(day.at)}, ${tasks(day.count)}`).join("; ")}`,
  );
</script>

<div class="flex gap-0.5" role="img" aria-label={summary} data-testid="dashboard-deadlines">
  {#each days as day, index (day.key)}
    <span class="flex min-w-0 flex-1 flex-col items-center gap-1" title="{dayName(day.at)}: {day.count === 0 ? none : tasks(day.count)}">
      <span class="flex h-8 w-full items-end rounded-xs bg-edgeSoft">
        {#if day.count > 0}
          <span class="w-full rounded-xs {index < 2 ? 'bg-warn' : 'bg-accent'}" style="height: {Math.max(20, (day.count / peak) * 100)}%"></span>
        {/if}
      </span>
      <span class="text-micro tabular-nums {index === 0 ? 'font-medium text-textPrimary' : 'text-textMuted'}">{new Date(day.at).getDate()}</span>
    </span>
  {/each}
</div>
