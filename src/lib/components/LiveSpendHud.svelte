<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Coins from "@lucide/svelte/icons/coins";
  import {
    computeLiveSpendHud,
    fetchSpendSummaryWhenReady,
    formatCompactTokens,
    formatUsd,
    SPEND_BREAKERS_UPDATED_EVENT,
    SPEND_USAGE_READ_EVENT,
    type SpendSummary,
  } from "../insights/spendHud";
  import type { TokenTotals } from "../ledger/runTimeline";
  import { createListenerTracker } from "../dom/listenerTracker";
  import { maviSummary } from "../mavi/summaryFacade.svelte";
  import { isTauri } from "../platform";
  import { isMainReady } from "../boot/bootReady";
  import { deferUntilMainReadyIdle } from "../boot/postReady";

  let {
    variant = "statusbar",
    repoPath = null,
    sessionIds = undefined,
    runTokens = null,
    model = null,
  }: {
    variant?: "statusbar" | "terminal" | "run";
    repoPath?: string | null;
    /** The `run` variant counts only these sessions of the summary. */
    sessionIds?: readonly string[];
    runTokens?: TokenTotals | null;
    model?: string | null;
  } = $props();

  let summary = $state<SpendSummary | null>(null);
  let fetchSeq = 0;

  async function refreshSpend(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await fetchSpendSummaryWhenReady(repo, () => mine === fetchSeq);
      if (next !== null && mine === fetchSeq) summary = next;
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
    // Caps saved in Settings change the verdict without any new spend.
    const onBreakersUpdated = () => {
      void refreshSpend(repo);
    };
    window.addEventListener(SPEND_BREAKERS_UPDATED_EVENT, onBreakersUpdated);
    if (isMainReady()) {
      untrack(() => {
        void refreshSpend(repo);
      });
      return () => {
        ++fetchSeq;
        window.removeEventListener(SPEND_BREAKERS_UPDATED_EVENT, onBreakersUpdated);
      };
    }
    const cancelIdle = deferUntilMainReadyIdle(() => {
      void refreshSpend(repo);
    });
    return () => {
      ++fetchSeq;
      cancelIdle();
      window.removeEventListener(SPEND_BREAKERS_UPDATED_EVENT, onBreakersUpdated);
    };
  });

  // The app reads usage by itself while the caps stop agents, and says when.
  $effect(() => {
    const repo = repoPath;
    if (!repo || !isTauri()) return;
    const listeners = createListenerTracker();
    void listen(SPEND_USAGE_READ_EVENT, () => {
      void refreshSpend(repo);
    })
      .then((unlisten) => listeners.track(unlisten))
      .catch(() => {});
    return () => listeners.dispose();
  });

  const maviSummaries = $derived(maviSummary.summaries());

  const hud = $derived(
    computeLiveSpendHud({
      variant,
      sessionIds,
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

<span
  class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 {hud.alertLevel === 'tripped'
    ? 'bg-danger/15 text-danger border border-danger/35'
    : hud.alertLevel === 'warn'
      ? 'bg-warn/15 text-warn border border-warn/35'
      : 'text-textMuted bg-surfaceHover/60'}"
  data-testid={testId}
  data-tone={tone}
  title={hud.alertReason ??
    `Live AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""}`}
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
</span>
