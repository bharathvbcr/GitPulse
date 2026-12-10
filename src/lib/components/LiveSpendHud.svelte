<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, Coins } from "@lucide/svelte";
  import {
    computeLiveSpendHud,
    formatCompactTokens,
    formatUsd,
    nextDailyOverrideExpiryDelayMs,
    openSpendBreakersSettings,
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
  }: {
    variant?: "statusbar" | "terminal" | "run";
    repoPath?: string | null;
    runTokens?: TokenTotals | null;
    model?: string | null;
  } = $props();

  let summary = $state<SpendSummary | null>(null);
  let nowMs = $state(Date.now());
  let fetchSeq = 0;

  async function refreshSpend(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.summary(repo);
      if (mine === fetchSeq && repoPath === repo) {
        summary = next;
        nowMs = Date.now();
      }
    } catch {
      // Backend spend endpoint may be unavailable or pending Wave-2 integration;
      // live Mavi + RunTimeline metrics still render cleanly.
    }
  }

  $effect(() => {
    const repo = repoPath;
    if (!repo) {
      ++fetchSeq;
      summary = null;
      return;
    }
    untrack(() => {
      void refreshSpend(repo);
    });
    if (typeof window === "undefined") return;
    const onUpdated = () => {
      void refreshSpend(repo);
    };
    window.addEventListener(SPEND_BREAKERS_UPDATED_EVENT, onUpdated);
    return () => window.removeEventListener(SPEND_BREAKERS_UPDATED_EVENT, onUpdated);
  });

  $effect(() => {
    const until = summary?.breakers.daily_override_until_utc;
    const repo = repoPath;
    if (!until) return;
    const delay = nextDailyOverrideExpiryDelayMs({ daily_override_until_utc: until }, Date.now());
    if (delay === null) return;
    const timer = setTimeout(() => {
      nowMs = Date.now();
      if (repo) void refreshSpend(repo);
    }, delay);
    return () => clearTimeout(timer);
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
      nowMs,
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
  onclick={openSpendBreakersSettings}
  class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 cursor-pointer transition-colors hover:brightness-110 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-accent {hud.alertLevel === 'tripped'
    ? 'bg-danger/15 text-danger border border-danger/35'
    : hud.alertLevel === 'warn'
      ? 'bg-warn/15 text-warn border border-warn/35'
      : 'text-textMuted bg-surfaceHover/60 border border-transparent hover:text-textPrimary'}"
  data-testid={testId}
  data-tone={tone}
  aria-label={hud.alertLevel === "tripped"
    ? `Spend circuit breaker tripped (${formatUsd(hud.costUsd)}). Open Spend Breakers in Settings.`
    : `Live AI spend ${formatUsd(hud.costUsd)}. Open Spend Breakers in Settings.`}
  title={hud.alertReason
    ? `${hud.alertReason} — Click to configure Spend Breakers in Settings`
    : `Live AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""} — Click to configure Spend Breakers`}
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
