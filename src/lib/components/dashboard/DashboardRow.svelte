<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { Snippet } from "svelte";

  /** One line of a Dashboard card: a mark, a name, a quieter second line, and one fact on the right. */
  interface Props {
    title: string;
    primary: string;
    secondary?: string;
    onclick: () => void;
    disabled?: boolean;
    lead?: Snippet;
    trailing?: Snippet;
  }
  let { title, primary, secondary = "", onclick, disabled = false, lead, trailing }: Props = $props();
</script>

<button type="button" class="gp-row w-full min-w-0 py-1 text-left disabled:cursor-default" {title} {disabled} {onclick}>
  {#if lead}<span class="flex w-4 shrink-0 justify-center">{@render lead()}</span>{/if}
  <span class="min-w-0 flex-1">
    <span class="block truncate text-xs">{primary}</span>
    {#if secondary}<span class="block truncate text-micro text-textMuted">{secondary}</span>{/if}
  </span>
  {#if trailing}<span class="flex shrink-0 items-center gap-1.5 text-micro tabular-nums text-textMuted">{@render trailing()}</span>{/if}
</button>
