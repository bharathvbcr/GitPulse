<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** A list whose rows change text while their number stays, as a file does that is read again. */
  import VirtualList from "../src/lib/components/VirtualList.svelte";
  let { rows, wrap = false }: { rows: number; wrap?: boolean } = $props();
  let text = $state("short");
  export function setText(next: string) {
    text = next;
  }
</script>

<div data-list style="width: 300px; height: 200px;">
  <VirtualList itemCount={rows} rowHeight={20} virtualize={!wrap} contentWidth={!wrap} class="h-full">
    {#snippet row(_, index)}
      <div style="min-height: 20px; white-space: {wrap ? 'pre-wrap' : 'pre'};">{index === 1 ? text : "row"}</div>
    {/snippet}
  </VirtualList>
</div>
