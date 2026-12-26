<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" generics="T">
  import type { Component, Snippet } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import Skeleton from "../Skeleton.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";

  /**
   * The one card shape on the Dashboard: what it is, how many, one small
   * picture, the few rows that matter, and a door to the page that has the
   * rest.
   *
   * `items: null` is "not known". It draws a skeleton while `loading` and a
   * dash otherwise, never a zero.
   */
  interface Props {
    id: string;
    title: string;
    icon: Component<{ size?: number; class?: string }>;
    items: readonly T[] | null;
    /** The headline number; the list's length unless the source counts better. */
    count?: number | null;
    /** `count` is a lower bound. */
    atLeast?: boolean;
    /** What the number counts, and the second fact worth reading. */
    caption: string;
    itemKey: (item: T) => string | number;
    row: Snippet<[T]>;
    visual?: Snippet;
    /** Plural, for "Show all 12 branches". */
    noun: string;
    empty: string;
    loading?: boolean;
    /** Why the numbers are missing, old or partial. */
    notice?: string | null;
    onRetry?: () => void;
    action?: { label: string; onClick: () => void } | null;
  }
  let {
    id, title, icon: Icon, items, count = items?.length ?? null, atLeast = false, caption, itemKey, row, visual,
    noun, empty, loading = false, notice = null, onRetry, action = null,
  }: Props = $props();

  /** Rows an expanded card draws. A repository can have thousands of remote branches; the count still says so. */
  const EXPANDED_ROWS = 100;
  let expanded = $state(false);
  const held = $derived((items ?? []).slice(0, EXPANDED_ROWS));
  const rows = $derived(previewSlice(held, expanded, LIST_PREVIEW_ROWS));
  const pending = $derived(loading && items === null);
</script>

<section
  class="gp-card flex min-w-0 flex-col gap-3 p-4"
  aria-labelledby="dashboard-{id}-title"
  aria-busy={pending ? "true" : undefined}
  data-dashboard-card={id}
>
  <header class="flex min-w-0 items-center gap-2">
    <span class="shrink-0 rounded-lg bg-accent/10 p-1.5 text-accent"><Icon size={14} /></span>
    <h3 id="dashboard-{id}-title" class="min-w-0 flex-1 truncate text-sm font-medium">{title}</h3>
    {#if action}
      <button type="button" class="gp-btn shrink-0" data-variant="ghost" data-size="sm" onclick={action.onClick}>
        {action.label} <ChevronRight size={12} />
      </button>
    {/if}
  </header>

  <p class="flex min-w-0 items-baseline gap-2">
    <span class="text-display font-semibold tabular-nums tracking-tight" data-dashboard-count>
      {#if count === null}—{:else}{count.toLocaleString()}{atLeast ? "+" : ""}{/if}
    </span>
    <span class="min-w-0 truncate text-meta text-textMuted" title={caption}>{caption}</span>
  </p>

  {#if notice}
    <div class="gp-notice text-meta" data-tone="unknown" role="status">
      <AlertTriangle size={13} class="mt-px shrink-0 text-unknown" />
      <span class="line-clamp-3 min-w-0 flex-1" title={notice}>{notice}</span>
      {#if onRetry}<button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>Try again</button>{/if}
    </div>
  {/if}

  {#if pending}
    <Skeleton count={3} />
  {:else if items !== null}
    {#if visual}{@render visual()}{/if}
    {#if items.length === 0}
      <p class="text-meta text-textMuted">{empty}</p>
    {:else}
      <ul class="flex min-w-0 flex-col gap-0.5 {expanded ? 'max-h-80 overflow-y-auto' : ''}">
        {#each rows as item (itemKey(item))}
          <li class="min-w-0">{@render row(item)}</li>
        {/each}
      </ul>
      <div class="mt-auto flex flex-col gap-1">
        {#if expanded && items.length > held.length}
          <p class="text-micro text-textMuted">The first {held.length} of {Math.max(count ?? 0, items.length).toLocaleString()} are listed here.</p>
        {/if}
        <ListPreviewToggle total={held.length} {noun} bind:expanded />
      </div>
    {/if}
  {/if}
</section>
