<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The editor's suggestion list. Focus never leaves the editor: it names the
   * active row through `aria-activedescendant` and owns every key, and this
   * draws the list and takes the pointer.
   */
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import type { Suggestion } from "../../files/editing/suggest";

  let {
    id,
    items,
    active,
    total,
    partial = false,
    x,
    top,
    bottom,
    onpick,
  }: {
    /** The listbox's id; row `n` is `{id}-{n}`. */
    id: string;
    items: readonly Suggestion[];
    active: number;
    total: number;
    /** Words came from only part of the file. */
    partial?: boolean;
    /** The caret's line box, in viewport pixels. */
    x: number;
    top: number;
    bottom: number;
    onpick: (index: number) => void;
  } = $props();

  let width = $state(0);
  let height = $state(0);
  let innerWidth = $state(0);
  let innerHeight = $state(0);
  let list: HTMLUListElement | undefined = $state();

  const INSET = 8;
  /** Under the line, or over it when there is more room there. */
  const above = $derived(bottom + height + INSET > innerHeight && top > innerHeight - bottom);
  const left = $derived(Math.max(INSET, Math.min(x, innerWidth - width - INSET)));
  const y = $derived(above ? Math.max(INSET, top - height - 2) : bottom + 2);

  $effect(() => {
    list?.children[active]?.scrollIntoView({ block: "nearest" });
  });

  const note = $derived(
    [
      total > items.length ? `${items.length} of ${total.toLocaleString()} shown, type more to narrow` : "",
      partial ? "Words are from the text near the cursor" : "",
    ]
      .filter(Boolean)
      .join(". "),
  );
</script>

<svelte:window bind:innerWidth bind:innerHeight />

<div
  use:portal={"body"}
  bind:clientWidth={width}
  bind:clientHeight={height}
  class="fixed gp-menu flex w-max min-w-48 max-w-96 flex-col font-mono text-meta"
  style="z-index: {LAYERS.MENU}; left: {left}px; top: {y}px;"
  data-testid="editor-suggest"
>
  <ul bind:this={list} {id} role="listbox" aria-label="Suggestions" class="max-h-48 overflow-y-auto gp-scroll">
    {#each items as item, index (index)}
      <li
        id="{id}-{index}"
        role="option"
        aria-selected={index === active}
        tabindex="-1"
        class="flex cursor-default items-center gap-3 rounded-lg px-2 py-1 {index === active
          ? 'bg-accent/15 text-accent'
          : 'text-textPrimary hover:bg-surfaceHover'}"
        onpointerdown={(event) => {
          // Keeps focus, and with it the caret, in the editor.
          event.preventDefault();
          if (event.button === 0) onpick(index);
        }}
      >
        <span class="truncate">{item.label}</span>
        {#if item.kind === "snippet"}
          <span class="ml-auto truncate font-sans text-micro text-textMuted">{item.detail || "Snippet"}</span>
        {/if}
      </li>
    {/each}
  </ul>
  {#if note}
    <p class="px-2 pt-1 font-sans text-micro text-textMuted">{note}</p>
  {/if}
</div>
