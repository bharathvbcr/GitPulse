<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Layers from "@lucide/svelte/icons/layers";
  import type { PrStackContext } from "../../github/prStackChain";

  let {
    stackContext,
    currentNumber,
    onSelectPr = undefined,
  }: {
    stackContext: PrStackContext;
    currentNumber: number;
    onSelectPr?: (number: number) => void;
  } = $props();
</script>

<nav
  class="flex flex-wrap items-center gap-2 rounded-md bg-background px-2.5 py-1.5 text-meta"
  aria-label="Pull request stack navigation"
  data-testid="pr-stack-nav"
>
  <span class="flex items-center gap-1.5 font-mono text-textPrimary shrink-0">
    <Layers size={12} class="text-accent shrink-0" />
    <span>Stack {stackContext.position} of {stackContext.total}</span>
    <span class="text-textMuted">(base: {stackContext.rootBaseRef})</span>
  </span>

  {#if stackContext.parent}
    {@const parent = stackContext.parent}
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="pr-stack-parent"
      title="Jump to parent PR #{parent.number}: {parent.title}"
      onclick={() => onSelectPr?.(parent.number)}
    >← Parent #{parent.number}</button>
  {/if}

  <div class="flex flex-wrap items-center gap-1" role="list" aria-label="Pull requests in stack">
    {#each stackContext.chain as item, index (item.number)}
      {@const isCurrent = item.number === currentNumber}
      {#if index > 0}
        <span class="text-textMuted font-mono" aria-hidden="true">→</span>
      {/if}
      <button
        type="button"
        class="gp-chip font-mono cursor-pointer transition-colors hover:border-accent/35"
        data-tone={isCurrent ? "accent" : "neutral"}
        data-testid={`pr-stack-item-${item.number}`}
        aria-current={isCurrent ? "page" : undefined}
        disabled={isCurrent || !onSelectPr}
        title={`#${item.number} ${item.title} (${item.head_ref} → ${item.base_ref})`}
        onclick={() => !isCurrent && onSelectPr?.(item.number)}
      >#{item.number}</button>
    {/each}
  </div>

  {#each stackContext.children as child (child.number)}
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="pr-stack-child"
      title="Jump to child PR #{child.number}: {child.title}"
      onclick={() => onSelectPr?.(child.number)}
    >Child #{child.number} →</button>
  {/each}
</nav>
