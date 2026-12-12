<script lang="ts">
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { untrack } from "svelte";
  import { AlertTriangle, Coins } from "@lucide/svelte";
  import {
    computeRunSpendBadge,
    formatCompactTokens,
    formatUsd,
    spendApi,
    type RunSpendSummary,
  } from "../insights/spendHud";
  import { isTauri } from "../platform";

  const RUN_POLL_INTERVAL_MS = 7_500;

  let {
    repoPath = null,
    sessionIds = [],
    open = true,
    active = true,
    live = false,
    refreshKey = 0,
    initialSummary = null,
  }: {
    repoPath?: string | null;
    sessionIds?: readonly string[];
    open?: boolean;
    active?: boolean;
    live?: boolean;
    refreshKey?: number | string;
    initialSummary?: RunSpendSummary | null;
  } = $props();

  let summary = $state<RunSpendSummary | null>(untrack(() => initialSummary));
  let fetchSeq = 0;

  async function refreshRunSpend(repo: string, ids: readonly string[]) {
    if (!isTauri() || !repo || ids.length === 0) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.runSummary(repo, ids);
      if (mine === fetchSeq) summary = next;
    } catch {
      // Keep last known run summary on transient IPC errors.
    }
  }

  $effect(() => {
    const repo = repoPath;
    const ids = [...sessionIds];
    const isOpen = open;
    const isActive = active;
    const isLive = live;
    const key = refreshKey;
    void key;

    if (!repo || ids.length === 0) {
      summary = initialSummary;
      return;
    }
    if (!isOpen || !isActive) return;

    untrack(() => {
      void refreshRunSpend(repo, ids);
    });

    if (!isLive || !isTauri()) return;
    // Stops while the window is in the background and rejoins with one read.
    return createAdaptiveTimer(() => {
      void refreshRunSpend(repo, ids);
    }, RUN_POLL_INTERVAL_MS);
  });

  const badge = $derived(computeRunSpendBadge(summary));
  const tone = $derived(
    badge.alertLevel === "tripped" ? "danger" : badge.alertLevel === "warn" ? "warn" : "neutral",
  );
  const titleText = $derived(
    badge.alertReason ??
      `Run spend ${formatUsd(badge.costUsd)} · ${formatCompactTokens(badge.totalTokens)} tokens${
        badge.model ? ` · ${badge.model}` : ""
      }${badge.contextPercent !== null ? ` · ${badge.contextPercent}% context` : ""}`,
  );
</script>

<span
  class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 {badge.alertLevel === 'tripped'
    ? 'bg-danger/15 text-danger border border-danger/35'
    : badge.alertLevel === 'warn'
      ? 'bg-warn/15 text-warn border border-warn/35'
      : 'text-textMuted bg-surfaceHover/60'}"
  data-testid="agent-activity-spend-hud"
  data-tone={tone}
  title={titleText}
>
  {#if badge.alertLevel !== "ok"}
    <AlertTriangle size={10} class="shrink-0" />
  {:else}
    <Coins size={10} class="shrink-0 opacity-75" />
  {/if}
  <span>{formatCompactTokens(badge.totalTokens)} tok</span>
  <span aria-hidden="true">·</span>
  <span>{formatUsd(badge.costUsd)}</span>
  {#if badge.contextPercent !== null}
    <span aria-hidden="true">·</span>
    <span>{badge.contextPercent}% ctx</span>
  {/if}
  {#if badge.alertLevel === "tripped"}
    <span class="font-sans font-semibold">CAP</span>
  {:else if badge.alertLevel === "warn"}
    <span class="font-sans font-semibold">!</span>
  {/if}
</span>
