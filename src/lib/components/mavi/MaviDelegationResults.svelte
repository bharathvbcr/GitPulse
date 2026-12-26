<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What the host told this thread's agent about the threads it delegated.
   * Folded, and named for what it is: other agents' output, not something the
   * person wrote. Rendered only once opened.
   */
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
  import MarkdownBody from "../MarkdownBody.svelte";
  import { countResults } from "../../mavi/delegation";

  let { text }: { text: string } = $props();

  const uid = $props.id();
  let open = $state(false);
  let count = $derived(countResults(text));
</script>

<div class="mavi-results rounded-lg" data-testid="mavi-delegation-results">
  <button
    type="button"
    class="mavi-results-head flex items-center gap-1.5 w-full text-left text-meta text-textMuted"
    aria-expanded={open}
    aria-controls="{uid}-body"
    onclick={() => (open = !open)}
  >
    <ChevronRight size={12} class="mavi-results-chevron shrink-0 {open ? 'mavi-results-chevron-open' : ''}" aria-hidden="true" />
    <CornerDownRight size={12} class="shrink-0" aria-hidden="true" />
    <span class="truncate text-textPrimary">Results from delegated threads</span>
    {#if count > 0}<span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">{count}</span>{/if}
    <span class="truncate">sent to this agent</span>
  </button>
  <div id="{uid}-body" hidden={!open}>
    {#if open}
      <div class="mavi-results-body"><MarkdownBody source={text} /></div>
    {/if}
  </div>
</div>

<style>
  .mavi-results {
    border: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.5);
  }
  .mavi-results-head {
    padding: 6px 10px;
  }
  .mavi-results-body {
    max-height: 24rem;
    overflow-y: auto;
    padding: 2px 12px 10px;
  }
  .mavi-results :global(.mavi-results-chevron-open) {
    transform: rotate(90deg);
  }
</style>
