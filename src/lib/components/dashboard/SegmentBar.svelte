<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { SEGMENT_CLASS, segmentSummary, type Segment } from "../../work/dashboard";

  /**
   * One proportional strip with its legend: what a list is made of, at a
   * glance. The legend carries every number, so no value is told by colour or
   * length alone, and a kind with nothing in it takes no room.
   */
  let { segments, label }: { segments: readonly Segment[]; label: string } = $props();

  const shown = $derived(segments.filter((segment) => segment.count > 0));
</script>

<div class="flex min-w-0 flex-col gap-2">
  <div class="flex h-2 w-full gap-0.5 overflow-hidden rounded-full" role="img" aria-label="{label}: {segmentSummary(segments)}">
    {#each shown as segment (segment.key)}
      <span
        class="h-full min-w-1 rounded-xs {SEGMENT_CLASS[segment.fill]}"
        style="flex: {segment.count} 1 0%"
        title="{segment.label}: {segment.count}"
      ></span>
    {:else}
      <span class="h-full w-full bg-edgeSoft"></span>
    {/each}
  </div>
  {#if shown.length > 0}
    <ul class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted">
      {#each shown as segment (segment.key)}
        <li class="inline-flex items-center gap-1.5">
          <span class="h-2 w-2 shrink-0 rounded-full {SEGMENT_CLASS[segment.fill]}" aria-hidden="true"></span>
          {segment.label}
          <span class="font-medium tabular-nums text-textPrimary">{segment.count.toLocaleString()}</span>
        </li>
      {/each}
    </ul>
  {/if}
</div>
