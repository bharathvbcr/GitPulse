<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, Coins, X } from "@lucide/svelte";
  import {
    computeLiveSpendHud,
    formatCompactTokens,
    formatUsd,
    spendApi,
    type SpendBreakerConfig,
    type SpendSummary,
  } from "../insights/spendHud";
  import type { TokenTotals } from "../ledger/runTimeline";
  import { maviStore } from "../mavi/store.svelte";
  import type { MaviSummary } from "../mavi/types";
  import { isTauri } from "../platform";
  import { LAYERS } from "../ui/layers";
  import { formatError } from "../ui/formatError";
  import Checkbox from "./Checkbox.svelte";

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
  let fetchSeq = 0;

  let popoverOpen = $state(false);
  let breakerEnabled = $state(false);
  let dailyCapInput = $state("");
  let sessionCapInput = $state("");
  let saving = $state(false);
  let saveError = $state<string | null>(null);
  let saveNotice = $state<string | null>(null);

  function syncFormFromSummary(next: SpendSummary | null) {
    if (!next) return;
    breakerEnabled = next.breakers.enabled;
    dailyCapInput =
      next.breakers.daily_cap_usd !== null ? String(next.breakers.daily_cap_usd) : "";
    sessionCapInput =
      next.breakers.session_cap_usd !== null ? String(next.breakers.session_cap_usd) : "";
  }

  async function refreshSpend(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.summary(repo);
      if (mine === fetchSeq) {
        summary = next;
        if (!popoverOpen) syncFormFromSummary(next);
      }
    } catch {
      // Backend spend endpoint may be unavailable; live Mavi + RunTimeline metrics still render cleanly.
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
  });

  function togglePopover() {
    popoverOpen = !popoverOpen;
    saveError = null;
    saveNotice = null;
    if (popoverOpen) {
      syncFormFromSummary(summary);
    }
  }

  function parseOptionalUsd(raw: string, label: string): { value: number | null; error: string | null } {
    const trimmed = raw.trim().replace(/^\$/, "");
    if (!trimmed) return { value: null, error: null };
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed) || parsed <= 0 || parsed > 100_000) {
      return { value: null, error: `${label} must be a positive USD amount.` };
    }
    return { value: Math.round(parsed * 100) / 100, error: null };
  }

  async function handleSaveBreakers() {
    saveError = null;
    saveNotice = null;
    const daily = parseOptionalUsd(dailyCapInput, "Daily spend cap");
    if (daily.error) {
      saveError = daily.error;
      return;
    }
    const session = parseOptionalUsd(sessionCapInput, "Session spend cap");
    if (session.error) {
      saveError = session.error;
      return;
    }
    const config: SpendBreakerConfig = {
      enabled: breakerEnabled,
      daily_cap_usd: daily.value,
      session_cap_usd: session.value,
    };
    saving = true;
    try {
      const saved = await spendApi.saveBreakers(config);
      breakerEnabled = saved.enabled;
      dailyCapInput = saved.daily_cap_usd !== null ? String(saved.daily_cap_usd) : "";
      sessionCapInput = saved.session_cap_usd !== null ? String(saved.session_cap_usd) : "";
      saveNotice = "Spend caps saved.";
      if (repoPath) {
        await refreshSpend(repoPath);
      }
    } catch (err) {
      saveError = formatError(err);
    } finally {
      saving = false;
    }
  }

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
    aria-expanded={popoverOpen}
    aria-label="Configure live AI spend circuit breakers"
    title={hud.alertReason ??
      `Live AI spend ${formatUsd(hud.costUsd)} · ${formatCompactTokens(hud.totalTokens)} tokens${hud.contextPercent !== null ? ` · ${hud.contextPercent}% context` : ""} (click to set spend caps)`}
    onclick={togglePopover}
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
    <div
      class="gp-card absolute right-0 {variant === 'statusbar' ? 'bottom-full mb-2' : 'top-full mt-2'} w-72 p-3 bg-surface shadow-float flex flex-col gap-2.5 text-left"
      style:z-index={LAYERS.POPOVER}
      role="dialog"
      aria-label="Spend circuit breakers"
      data-testid="spend-breakers-popover"
    >
      <div class="flex items-center justify-between gap-2">
        <span class="text-xs font-semibold text-textPrimary">Spend circuit breakers</span>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close spend caps"
          onclick={() => (popoverOpen = false)}
        >
          <X size={12} />
        </button>
      </div>

      <label class="flex items-center gap-2 text-meta text-textPrimary cursor-pointer">
        <Checkbox
          checked={breakerEnabled}
          ariaLabel="Enable spend circuit breakers"
          onchange={(next) => (breakerEnabled = next)}
        />
        <span>Enforce daily and session caps</span>
      </label>

      <div class="grid grid-cols-2 gap-2">
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Daily cap (USD)</span>
          <input
            type="text"
            inputmode="decimal"
            class="gp-field font-mono text-xs tabular-nums"
            placeholder="25.00"
            bind:value={dailyCapInput}
            data-testid="spend-daily-cap-input"
          />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Session cap (USD)</span>
          <input
            type="text"
            inputmode="decimal"
            class="gp-field font-mono text-xs tabular-nums"
            placeholder="5.00"
            bind:value={sessionCapInput}
            data-testid="spend-session-cap-input"
          />
        </label>
      </div>

      {#if saveError}
        <div class="gp-notice text-micro" data-tone="danger" role="alert">{saveError}</div>
      {:else if saveNotice}
        <div class="gp-notice text-micro" data-tone="ok" role="status">{saveNotice}</div>
      {/if}

      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => (popoverOpen = false)}
        >
          Close
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={saving}
          onclick={() => void handleSaveBreakers()}
          data-testid="spend-breakers-save-btn"
        >
          {saving ? "Saving…" : "Save"}
        </button>
      </div>
    </div>
  {/if}
</span>
