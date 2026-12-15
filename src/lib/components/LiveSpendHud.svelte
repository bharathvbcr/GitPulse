<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { AlertTriangle, Coins } from "@lucide/svelte";
  import {
    buildTimedOverrideLease,
    computeBurnRateUsdPerHour,
    computeLiveSpendHud,
    formatCompactTokens,
    formatRemainingTime,
    formatUsd,
    getActiveOverrides,
    spendApi,
    type SpendBoostPreset,
    type SpendSummary,
  } from "../insights/spendHud";
  import type { TokenTotals } from "../ledger/runTimeline";
  import { maviStore } from "../mavi/store.svelte";
  import type { MaviSummary } from "../mavi/types";
  import { isTauri } from "../platform";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { formatError } from "../ui/formatError";

  const loadDrawer = () => import("./LiveSpendHudDrawer.svelte");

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
  let drawerOpen = $state(false);
  let saving = $state(false);
  let drawerError = $state<string | null>(null);
  let nowMs = $state(Date.now());
  let fetchSeq = 0;

  async function refreshSpend(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    try {
      const next = await spendApi.summary(repo);
      if (mine === fetchSeq) summary = next;
    } catch {
      // Backend spend endpoint may be unavailable; live Mavi + RunTimeline metrics still render.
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

  onMount(() => {
    const onSpendUpdated = () => {
      if (repoPath) void refreshSpend(repoPath);
    };
    window.addEventListener("waylode:spend-updated", onSpendUpdated);
    const stopTimer = createAdaptiveTimer(() => {
      const prev = nowMs;
      const next = Date.now();
      nowMs = next;
      const hadActive = getActiveOverrides(summary?.breakers.overrides, prev).length > 0;
      const stillActive = getActiveOverrides(summary?.breakers.overrides, next).length > 0;
      if (hadActive && !stillActive && repoPath) {
        void refreshSpend(repoPath);
      }
    }, 1000);
    return () => {
      stopTimer();
      window.removeEventListener("waylode:spend-updated", onSpendUpdated);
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

  const activeOverrides = $derived(
    getActiveOverrides(
      summary?.breaker_status.active_overrides ?? summary?.breakers.overrides,
      nowMs,
    ),
  );

  const primaryOverride = $derived(activeOverrides[0] ?? null);
  const primaryCountdown = $derived(
    primaryOverride ? formatRemainingTime(primaryOverride.expires_at_utc, nowMs) : null,
  );
  const burnRateUsdPerHour = $derived(computeBurnRateUsdPerHour(maviSummaries, nowMs));
  const effectiveDailyCap = $derived(
    summary?.breaker_status.effective_daily_cap_usd ?? summary?.breakers.daily_cap_usd ?? null,
  );
  const effectiveSessionCap = $derived(
    summary?.breaker_status.effective_session_cap_usd ?? summary?.breakers.session_cap_usd ?? null,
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

  function toggleDrawer() {
    drawerOpen = !drawerOpen;
    drawerError = null;
    if (drawerOpen && repoPath) {
      void refreshSpend(repoPath);
    }
  }

  async function grantPresetBoost(preset: SpendBoostPreset) {
    saving = true;
    drawerError = null;
    try {
      const base = summary?.breakers ?? {
        enabled: true,
        daily_cap_usd: 25,
        session_cap_usd: 5,
        overrides: [],
      };
      const trippedSid = summary?.breaker_status.tripped_sessions[0] ?? null;
      const lease = buildTimedOverrideLease({
        extraDailyUsd: preset.extraUsd,
        extraSessionUsd: preset.extraUsd,
        durationMinutes: preset.durationMinutes,
        sessionId: trippedSid,
        reason: `HUD quick boost (${preset.label})`,
      });
      const existing = getActiveOverrides(base.overrides, Date.now());
      await spendApi.saveBreakers(
        {
          ...base,
          overrides: [...existing, lease],
        },
        repoPath,
      );
      if (repoPath) {
        await refreshSpend(repoPath);
      }
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent("waylode:spend-updated"));
      }
    } catch (err) {
      drawerError = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function revokeOverride(id: string) {
    if (!summary) return;
    saving = true;
    drawerError = null;
    try {
      const remaining = getActiveOverrides(summary.breakers.overrides, Date.now()).filter(
        (o) => o.id !== id,
      );
      await spendApi.saveBreakers(
        {
          ...summary.breakers,
          overrides: remaining,
        },
        repoPath,
      );
      if (repoPath) {
        await refreshSpend(repoPath);
      }
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent("waylode:spend-updated"));
      }
    } catch (err) {
      drawerError = formatError(err);
    } finally {
      saving = false;
    }
  }

  function openAgentSettings() {
    drawerOpen = false;
    if (typeof window !== "undefined") {
      window.dispatchEvent(
        new CustomEvent("waylode:open-settings", { detail: { section: "agents" } }),
      );
    }
  }
</script>

<span class="relative inline-flex items-center shrink-0">
  <button
    type="button"
    class="inline-flex items-center gap-1.5 font-mono text-micro tabular-nums shrink-0 rounded px-1.5 py-0.5 cursor-pointer transition-colors {hud.alertLevel === 'tripped'
      ? 'bg-danger/15 text-danger border border-danger/35 hover:bg-danger/25'
      : hud.alertLevel === 'warn'
        ? 'bg-warn/15 text-warn border border-warn/35 hover:bg-warn/25'
        : 'text-textMuted bg-surfaceHover/60 hover:bg-surfaceHover'}"
    data-testid={testId}
    data-tone={tone}
    aria-expanded={drawerOpen}
    aria-haspopup="dialog"
    onclick={toggleDrawer}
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
    {#if primaryCountdown}
      <span aria-hidden="true">·</span>
      <span class="text-warn font-sans font-medium" data-testid="spend-hud-override-countdown">
        +{primaryCountdown}
      </span>
    {/if}
    {#if hud.alertLevel === "tripped"}
      <span class="font-sans font-semibold">CAP</span>
    {:else if hud.alertLevel === "warn"}
      <span class="font-sans font-semibold">!</span>
    {/if}
  </button>

  {#if drawerOpen}
    {#await loadDrawer() then { default: Drawer }}
      <Drawer
        {variant}
        {hud}
        {effectiveDailyCap}
        {effectiveSessionCap}
        {burnRateUsdPerHour}
        {activeOverrides}
        {nowMs}
        {saving}
        {drawerError}
        onClose={() => (drawerOpen = false)}
        onGrantPreset={(preset) => void grantPresetBoost(preset)}
        onRevokeOverride={(id) => void revokeOverride(id)}
        onOpenSettings={openAgentSettings}
      />
    {/await}
  {/if}
</span>
