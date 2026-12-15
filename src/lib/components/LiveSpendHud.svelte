<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, Coins } from "@lucide/svelte";
  import {
    computeLiveSpendHud,
    formatCompactTokens,
    formatUsd,
    SPEND_BREAKERS_UPDATED_EVENT,
    spendApi,
    type SpendSummary,
  } from "../insights/spendHud";
  import type { TokenTotals } from "../ledger/runTimeline";
  import { maviStore } from "../mavi/store.svelte";
  import type { MaviSummary } from "../mavi/types";
  import { isTauri } from "../platform";

  let {
    variant = "statusbar",
    repoPath = null,
    runTokens = null,
    model = null,
    onOpenSettings,
  }: {
    variant?: "statusbar" | "terminal" | "run";
    repoPath?: string | null;
    runTokens?: TokenTotals | null;
    model?: string | null;
    onOpenSettings?: () => void;
  } = $props();

  let summary = $state<SpendSummary | null>(null);
  let fetchSeq = 0;

  async function refreshSpend(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.summary(repo);
      if (mine === fetchSeq) summary = next;
    } catch {
      // Backend spend endpoint may be unavailable or pending Wave-2 integration;
      // live Mavi + RunTimeline metrics still render cleanly.
    }
  }

  function openSpendSettings() {
    onOpenSettings?.();
    if (typeof window !== "undefined") {
      window.dispatchEvent(
        new CustomEvent("waylode:open-settings", { detail: { section: "agents" } }),
      );
    }
  }

  $effect(() => {
    const repo = repoPath;
    if (!repo) {
      summary = null;
      return;
    }
    untrack(() => {
      void refreshSpend(repo);
    });
    if (typeof window === "undefined") return;
    const onBreakersUpdated = () => {
      void refreshSpend(repo);
    };
    window.addEventListener(SPEND_BREAKERS_UPDATED_EVENT, onBreakersUpdated);
    return () => {
      window.removeEventListener(SPEND_BREAKERS_UPDATED_EVENT, onBreakersUpdated);
    };
  });

  const maviSummaries = $derived(
    maviStore.records
      .map((r) => maviStore.summaryOf(r))
      .filter((s): s is MaviSummary => s !== null),
  );

  const hud = $derived(
    computeLiveSpendHud({
      summary,
      maviSummaries,
      runTokens,
      model,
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
</script>

<button
  type="button"
  class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 cursor-pointer hover:bg-surfaceHover transition-colors {hud.alertLevel === 'tripped'
    ? 'bg-danger/15 text-danger border border-danger/35'
    : hud.alertLevel === 'warn'
      ? 'bg-warn/15 text-warn border border-warn/35'
      : 'text-textMuted bg-surfaceHover/60'}"
  data-testid={testId}
  data-tone={tone}
  onclick={openSpendSettings}
  aria-label="Open spend circuit breaker settings"
  title={hud.alertReason ??
    `Live AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""} · Click to edit spend caps`}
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
