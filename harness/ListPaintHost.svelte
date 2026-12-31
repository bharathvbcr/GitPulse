<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** The app's list, filled with rows a pixel reader can tell from the background. */
  import VirtualList from "../src/lib/components/VirtualList.svelte";
  /** Rows three times as wide as the list, as code is: it scrolls sideways too. */
  let { wide = false, from = 0 }: { wide?: boolean; /** The first of the wide rows. */ from?: number } = $props();
  const items = Array.from({ length: 5_000 }, (_, i) => i);
</script>

<div data-list style="width: 300px; height: 100%;">
  <VirtualList {items} rowHeight={28} contentWidth={wide} class="h-full">
    {#snippet row(item)}
      <div style="height: 28px; padding-bottom: 4px; {wide && item !== undefined && item >= from ? 'width: 900px;' : ''}"><div data-row={item} style="height: 24px; background: #f0f; font: 12px monospace;">row{item}</div></div>
    {/snippet}
  </VirtualList>
</div>
