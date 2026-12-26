<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** The start of a binary file as offset, hex and ASCII columns. */
  import { bytesFromBase64Prefix, hexDumpRows } from "../../files/hexDump";

  let { base64 }: { base64: string } = $props();

  const hexRows = $derived(hexDumpRows(bytesFromBase64Prefix(base64)));
</script>

<div class="space-y-1 font-mono text-meta leading-5 select-text" data-testid="hex-dump">
  <div class="flex items-center gap-4 text-faint pb-1 select-none font-semibold min-w-max">
    <span class="w-20">Offset</span>
    <span class="flex-1">00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F</span>
    <span class="w-36">Decoded ASCII</span>
  </div>
  {#each hexRows as r (r.offset)}
    <div class="flex items-center gap-4 hover:bg-surface/60 transition-colors min-w-max">
      <span class="w-20 text-accent font-semibold select-none">{r.offset}</span>
      <span class="flex-1 text-textPrimary/90 tracking-wider">
        {r.hex.slice(0, 8).join(" ")} &nbsp; {r.hex.slice(8).join(" ")}
      </span>
      <span class="w-36 text-ok font-medium">{r.ascii}</span>
    </div>
  {/each}
</div>
