<script lang="ts">
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { untrack } from "svelte";
  import { TriangleAlert, Coins, ShieldOff } from "@lucide/svelte";
  import {
    computeLiveSpendHud,
    formatCompactTokens,
    formatRemainingWaiver,
    formatUsd,
    SPEND_BREAKERS_CHANGED_EVENT,
    spendApi,
    type SpendSummary,
  } from "../insights/spendHud";
  import { maviStore } from "../mavi/store.svelte";
  import type { MaviSummary } from "../mavi/types";
  import { isTauri } from "../platform";
  import { restoreFocusTo } from "../ui/popover";
  import LazyMount from "./LazyMount.svelte";

  const loadSpendPopover = () => import("./LiveSpendPopover.svelte");

  const POLL_INTERVAL_MS = 10_000;

  let {
    variant = "statusbar",
    repoPath = null,
    model = null,
    initialSummary = null,
  }: {
    variant?: "statusbar" | "terminal";
    repoPath?: string | null;
    model?: string | null;
    initialSummary?: SpendSummary | null;
  } = $props();

  let summary = $state<SpendSummary | null>(null);
  let open = $state(false);
  let triggerEl = $state<HTMLButtonElement | null>(null);
  let fetchSeq = 0;

  const activeSummary = $derived(summary ?? initialSummary);

  async function refreshSpend(repo: string | null) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.summary(repo);
      if (mine === fetchSeq) summary = next;
    } catch {
      // Backend spend endpoint may be unavailable; live Mavi metrics still render cleanly.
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
    if (!isTauri()) return;
    // Stops while the window is in the background and rejoins with one read.
    return createAdaptiveTimer(() => {
      void refreshSpend(repo);
    }, POLL_INTERVAL_MS);
  });

  $effect(() => {
    if (typeof window === "undefined") return;
    const onChanged = () => {
      if (repoPath) void refreshSpend(repoPath);
    };
    window.addEventListener(SPEND_BREAKERS_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(SPEND_BREAKERS_CHANGED_EVENT, onChanged);
  });

  const maviSummaries = $derived(
    maviStore.records
      .map((r) => maviStore.summaryOf(r))
      .filter((s): s is MaviSummary => s !== null),
  );

  const hud = $derived(
    computeLiveSpendHud({
      summary: activeSummary,
      maviSummaries,
      model,
    }),
  );

  const testId = $derived(variant === "terminal" ? "terminal-spend-hud" : "statusbar-spend-hud");

  const tone = $derived(
    hud.alertLevel === "tripped"
      ? "danger"
      : hud.alertLevel === "waived"
        ? "info"
        : hud.alertLevel === "warn"
          ? "warn"
          : "neutral",
  );

  function closePanel(restoreFocus = false): void {
    open = false;
    if (restoreFocus) restoreFocusTo(triggerEl);
  }

  function togglePanel(): void {
    if (open) {
      closePanel(false);
    } else {
      open = true;
      if (repoPath) void refreshSpend(repoPath);
    }
  }
</script>

<button
  bind:this={triggerEl}
  type="button"
  onclick={togglePanel}
  data-spend-hud-trigger
  aria-haspopup="dialog"
  aria-expanded={open}
  class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 cursor-pointer transition-colors {hud.alertLevel === 'tripped'
    ? 'bg-danger/15 text-danger border border-danger/35 hover:bg-danger/20'
    : hud.alertLevel === 'waived'
      ? 'bg-info/15 text-info border border-info/35 hover:bg-info/20'
      : hud.alertLevel === 'warn'
        ? 'bg-warn/15 text-warn border border-warn/35 hover:bg-warn/20'
        : 'text-textMuted bg-surfaceHover/60 hover:text-textPrimary hover:bg-surfaceHover'}"
  data-testid={testId}
  data-tone={tone}
  title={hud.alertReason ??
    `Live AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""}`}
>
  {#if hud.alertLevel === "waived"}
    <ShieldOff size={10} class="shrink-0" aria-hidden="true" />
  {:else if hud.alertLevel !== "ok"}
    <TriangleAlert size={10} class="shrink-0" aria-hidden="true" />
  {:else}
    <Coins size={10} class="shrink-0 opacity-75" aria-hidden="true" />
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
  {:else if hud.alertLevel === "waived"}
    <span class="font-sans font-semibold">WAIVED</span>
    {#if hud.soonestWaiverExpiryUtc}
      <span class="font-sans opacity-80">{formatRemainingWaiver(hud.soonestWaiverExpiryUtc)}</span>
    {/if}
  {:else if hud.alertLevel === "warn"}
    <span class="font-sans font-semibold">!</span>
  {/if}
</button>

{#if open}
  <LazyMount
    load={loadSpendPopover}
    name="Spend override popover"
    props={{
      variant,
      repoPath,
      summary: activeSummary,
      hud,
      triggerEl,
      onClose: closePanel,
      onRefresh: () => refreshSpend(repoPath),
    }}
  />
{/if}
