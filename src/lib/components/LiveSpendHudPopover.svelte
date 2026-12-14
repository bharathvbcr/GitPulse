<script lang="ts">
  import { RefreshCw } from "@lucide/svelte";
  import {
    formatCompactTokens,
    formatUsd,
    type LiveSpendHudModel,
    type SpendScope,
  } from "../insights/spendHud";
  import { spendStore } from "../insights/spendStore.svelte";
  import { LAYERS } from "../ui/layers";

  let {
    hud,
    effectiveScope,
    scopeLabel,
    onSelectScope,
  }: {
    hud: LiveSpendHudModel;
    effectiveScope: SpendScope;
    scopeLabel: string;
    onSelectScope: (next: SpendScope) => void;
  } = $props();
</script>

<div
  class="absolute right-0 bottom-full mb-1.5 w-64 rounded-md border border-edge bg-surface p-2.5 shadow-lg text-micro text-textPrimary flex flex-col gap-2"
  style="z-index: {LAYERS.MENU};"
  data-testid="spend-hud-popover"
  role="dialog"
  aria-label="AI Spend Details"
>
  <div class="flex items-center justify-between gap-2">
    <span class="font-medium text-textPrimary">AI Spend</span>
    <div
      class="inline-flex items-center rounded border border-edge bg-background/60 p-0.5 gap-0.5"
      role="group"
      aria-label="Spend scope"
    >
      <button
        type="button"
        class="px-1.5 py-0.5 rounded text-micro cursor-pointer {effectiveScope === 'today'
          ? 'bg-accent text-accentFg font-medium'
          : 'text-textMuted hover:text-textPrimary'}"
        data-testid="spend-scope-today"
        onclick={() => onSelectScope("today")}
      >
        Today
      </button>
      <button
        type="button"
        class="px-1.5 py-0.5 rounded text-micro cursor-pointer {effectiveScope === 'month'
          ? 'bg-accent text-accentFg font-medium'
          : 'text-textMuted hover:text-textPrimary'}"
        data-testid="spend-scope-month"
        onclick={() => onSelectScope("month")}
      >
        MTD
      </button>
      <button
        type="button"
        class="px-1.5 py-0.5 rounded text-micro cursor-pointer {effectiveScope === 'run'
          ? 'bg-accent text-accentFg font-medium'
          : 'text-textMuted hover:text-textPrimary'}"
        data-testid="spend-scope-run"
        onclick={() => onSelectScope("run")}
      >
        Run
      </button>
    </div>
  </div>

  <div class="grid grid-cols-2 gap-1 font-mono text-textMuted rounded bg-background/50 p-1.5">
    <span>Spend ({scopeLabel})</span>
    <span class="text-right text-textPrimary tabular-nums">{formatUsd(hud.costUsd)}</span>
    <span>Input</span>
    <span class="text-right tabular-nums">{formatCompactTokens(hud.inputTokens)}</span>
    <span>Output</span>
    <span class="text-right tabular-nums">{formatCompactTokens(hud.outputTokens)}</span>
    <span>Cache read</span>
    <span class="text-right tabular-nums">{formatCompactTokens(hud.cacheReadTokens)}</span>
    <span>Cache write</span>
    <span class="text-right tabular-nums">{formatCompactTokens(hud.cacheCreationTokens)}</span>
    {#if hud.activeModel}
      <span>Model</span>
      <span class="text-right truncate text-textPrimary">{hud.activeModel}</span>
    {/if}
  </div>

  <div class="flex items-center justify-between gap-2 pt-0.5">
    <span class="text-textMuted truncate">
      {spendStore.pricingNotice ??
        (spendStore.summary?.pricing_source === "models.dev_cache"
          ? "Local cache"
          : "Manvi offline")}
    </span>
    <button
      type="button"
      class="inline-flex items-center gap-1 rounded border border-edge px-1.5 py-0.5 text-micro text-textMuted hover:text-textPrimary hover:bg-surfaceHover cursor-pointer"
      data-testid="spend-refresh-pricing-btn"
      disabled={spendStore.refreshingPricing}
      onclick={() => void spendStore.refreshPricing()}
    >
      <RefreshCw size={10} class={spendStore.refreshingPricing ? "animate-spin" : ""} />
      <span>Refresh pricing</span>
    </button>
  </div>
  {#if spendStore.error}
    <p class="text-danger text-micro break-words">{spendStore.error}</p>
  {/if}
</div>
