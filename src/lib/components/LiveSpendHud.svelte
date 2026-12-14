<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, Coins } from "@lucide/svelte";
  import {
    computeLiveSpendHud,
    formatCompactTokens,
    formatUsd,
    type SpendScope,
  } from "../insights/spendHud";
  import { spendStore } from "../insights/spendStore.svelte";
  import type { TokenTotals } from "../ledger/runTimeline";
  import { maviStore } from "../mavi/store.svelte";
  import type { MaviSummary } from "../mavi/types";

  let {
    variant = "statusbar",
    repoPath = null,
    runTokens = null,
    model = null,
  }: {
    variant?: "statusbar" | "terminal" | "run";
    repoPath?: string | null;
    runTokens?: TokenTotals | null;
    model?: string | null;
  } = $props();

  let popoverOpen = $state(false);
  let userPickedScope = $state(false);

  $effect(() => {
    const repo = repoPath;
    untrack(() => {
      if (repo !== spendStore.repoPath) {
        void spendStore.refresh(repo);
      }
    });
  });

  const maviSummaries = $derived(
    maviStore.records
      .map((r) => maviStore.summaryOf(r))
      .filter((s): s is MaviSummary => s !== null),
  );

  const effectiveScope = $derived<SpendScope>(
    userPickedScope
      ? spendStore.scope
      : variant === "run" && runTokens
        ? "run"
        : spendStore.scope,
  );

  const hud = $derived(
    computeLiveSpendHud({
      summary: spendStore.summary,
      maviSummaries,
      runTokens,
      model,
      scope: effectiveScope,
    }),
  );

  const testId = $derived(
    variant === "terminal"
      ? "terminal-spend-hud"
      : variant === "run"
        ? "agent-activity-spend-hud"
        : "statusbar-spend-hud",
  );

  const tone = $derived(
    hud.alertLevel === "tripped" ? "danger" : hud.alertLevel === "warn" ? "warn" : "neutral",
  );

  const scopeLabel = $derived(
    effectiveScope === "month" ? "MTD" : effectiveScope === "run" ? "Run" : "Today",
  );

  function selectScope(next: SpendScope) {
    userPickedScope = true;
    spendStore.setScope(next);
  }
</script>

<span class="relative inline-flex items-center shrink-0">
  <button
    type="button"
    class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 cursor-pointer {hud.alertLevel === 'tripped'
      ? 'bg-danger/15 text-danger border border-danger/35'
      : hud.alertLevel === 'warn'
        ? 'bg-warn/15 text-warn border border-warn/35'
        : 'text-textMuted bg-surfaceHover/60 hover:bg-surfaceHover'}"
    data-testid={testId}
    data-tone={tone}
    data-scope={effectiveScope}
    aria-expanded={popoverOpen}
    aria-label="Toggle AI spend scope and breakdown"
    title={hud.alertReason ??
      `${scopeLabel} AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""}`}
    onclick={() => {
      popoverOpen = !popoverOpen;
    }}
  >
    {#if hud.alertLevel !== "ok"}
      <AlertTriangle size={10} class="shrink-0" />
    {:else}
      <Coins size={10} class="shrink-0 opacity-75" />
    {/if}
    <span>{formatCompactTokens(hud.totalTokens)} tok</span>
    <span aria-hidden="true">·</span>
    <span>{formatUsd(hud.costUsd)}</span>
    {#if hud.contextPercent !== null}
      <span aria-hidden="true">·</span>
      <span>{hud.contextPercent}% ctx</span>
    {/if}
    {#if hud.alertLevel === "tripped"}
      <span class="font-sans font-semibold">CAP</span>
    {:else if hud.alertLevel === "warn"}
      <span class="font-sans font-semibold">!</span>
    {/if}
  </button>

  {#if popoverOpen}
    {#await import("./LiveSpendHudPopover.svelte") then { default: LiveSpendHudPopover }}
      <LiveSpendHudPopover
        {hud}
        {effectiveScope}
        {scopeLabel}
        onSelectScope={selectScope}
      />
    {/await}
  {/if}
</span>
