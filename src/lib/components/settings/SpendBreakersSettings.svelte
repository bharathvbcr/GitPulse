<script lang="ts">
  import { onMount } from "svelte";
  import { Clock, RefreshCw, Save, ShieldAlert, Trash2 } from "@lucide/svelte";
  import {
    formatRemainingTime,
    formatUsd,
    getActiveOverrides,
    spendApi,
    type SpendBreakerConfig,
    type SpendOverrideLease,
    type SpendSummary,
  } from "../../insights/spendHud";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let {
    active = false,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  let enabled = $state(true);
  let dailyCapInput = $state("25");
  let sessionCapInput = $state("5");
  let overrides = $state<SpendOverrideLease[]>([]);
  let summary = $state<SpendSummary | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let nowMs = $state(Date.now());
  let loadedRepo = $state<string | null>(null);

  const activeOverrides = $derived(getActiveOverrides(overrides, nowMs));

  function applyConfig(cfg: SpendBreakerConfig) {
    enabled = cfg.enabled;
    dailyCapInput = cfg.daily_cap_usd !== null ? String(cfg.daily_cap_usd) : "";
    sessionCapInput = cfg.session_cap_usd !== null ? String(cfg.session_cap_usd) : "";
    overrides = cfg.overrides ?? [];
  }

  async function load() {
    const repo = repoPath?.trim() ?? "";
    if (!repo) {
      loadedRepo = "";
      return;
    }
    loading = true;
    error = null;
    try {
      const next = await spendApi.summary(repo);
      summary = next;
      applyConfig(next.breakers);
      loadedRepo = repo;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const repo = repoPath?.trim() ?? "";
    if (active && repo && loadedRepo !== repo && !loading) {
      void load();
    }
  });

  onMount(() => {
    if (active && repoPath) void load();
    return createAdaptiveTimer(() => {
      nowMs = Date.now();
    }, 1000);
  });

  function parseOptionalCap(raw: string, label: string): { ok: true; value: number | null } | { ok: false; error: string } {
    const trimmed = raw.trim();
    if (!trimmed) return { ok: true, value: null };
    const n = Number(trimmed);
    if (!Number.isFinite(n) || n <= 0 || n > 100_000) {
      return { ok: false, error: `${label} must be greater than $0.00 and at most $100,000.` };
    }
    return { ok: true, value: n };
  }

  async function persist(nextOverrides: SpendOverrideLease[], successMessage: string) {
    const daily = parseOptionalCap(dailyCapInput, "Daily USD cap");
    if (!daily.ok) {
      error = daily.error;
      return;
    }
    const session = parseOptionalCap(sessionCapInput, "Per-session USD cap");
    if (!session.ok) {
      error = session.error;
      return;
    }
    saving = true;
    error = null;
    notice = null;
    try {
      const saved = await spendApi.saveBreakers(
        {
          enabled,
          daily_cap_usd: daily.value,
          session_cap_usd: session.value,
          overrides: nextOverrides,
        },
        repoPath,
      );
      applyConfig(saved);
      notice = successMessage;
      if (repoPath) {
        summary = await spendApi.summary(repoPath);
      }
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent("waylode:spend-updated"));
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  function handleSave() {
    void persist(activeOverrides, "Saved spend circuit breaker settings.");
  }

  function handleRevokeOverride(id: string) {
    const remaining = overrides.filter((o) => o.id !== id);
    void persist(remaining, "Revoked timed spend override and restored default caps.");
  }
</script>

<div class="flex flex-col gap-3" data-testid="spend-breakers-settings">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <ShieldAlert size={12} class="text-accent" />
        <span>Spend Circuit Breakers</span>
      </h4>
      <p class="text-micro text-textMuted">
        Enforce local daily and per-session USD caps across Mavi, ACP, Terminal, Hooks, and MCP. Fails closed when armed.
      </p>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || !repoPath}
        onclick={() => void load()}
        data-testid="spend-breakers-reload-btn"
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Reload</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={saving}
        onclick={handleSave}
        data-testid="spend-breakers-save-btn"
      >
        <Save size={11} />
        <span>Save</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  <div class="py-1" data-testid="spend-breakers-enabled-toggle">
    <Checkbox
      label="Enable spend circuit breakers"
      checked={enabled}
      onchange={(next) => (enabled = next)}
    />
  </div>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <div class="flex flex-col gap-1">
      <label for="spend-daily-cap" class="text-micro text-textMuted">Daily cap (USD)</label>
      <input
        id="spend-daily-cap"
        type="number"
        min="0.01"
        max="100000"
        step="0.5"
        placeholder="25.00 (empty = none)"
        class="gp-field text-xs font-mono"
        bind:value={dailyCapInput}
        data-testid="spend-daily-cap-input"
      />
    </div>
    <div class="flex flex-col gap-1">
      <label for="spend-session-cap" class="text-micro text-textMuted">Per-session cap (USD)</label>
      <input
        id="spend-session-cap"
        type="number"
        min="0.01"
        max="100000"
        step="0.5"
        placeholder="5.00 (empty = none)"
        class="gp-field text-xs font-mono"
        bind:value={sessionCapInput}
        data-testid="spend-session-cap-input"
      />
    </div>
  </div>

  {#if summary}
    <div class="flex items-center justify-between gap-2 text-micro text-textMuted font-mono rounded bg-surfaceHover/40 px-2.5 py-1.5">
      <span>Today: {formatUsd(summary.today_cost_usd)}</span>
      <span>Month: {formatUsd(summary.month_cost_usd)}</span>
      <span class="gp-chip" data-tone={summary.breaker_status.tripped ? "danger" : summary.breaker_status.armed ? "ok" : "neutral"}>
        {summary.breaker_status.tripped ? "Tripped" : summary.breaker_status.armed ? "Armed" : "Off"}
      </span>
    </div>
  {/if}

  <div class="flex flex-col gap-1.5 pt-1" data-testid="spend-active-overrides">
    <div class="flex items-center justify-between">
      <span class="text-micro font-medium text-textPrimary flex items-center gap-1">
        <Clock size={11} class="text-textMuted" />
        <span>Active timed overrides ({activeOverrides.length})</span>
      </span>
    </div>
    {#if activeOverrides.length === 0}
      <p class="text-micro text-textMuted">
        No active timed overrides. Use the spend badge in the status bar to grant a temporary boost when needed.
      </p>
    {:else}
      <ul class="flex flex-col gap-1.5">
        {#each activeOverrides as lease (lease.id)}
          {@const remaining = formatRemainingTime(lease.expires_at_utc, nowMs)}
          <li
            class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
            data-testid="spend-override-row"
          >
            <div class="min-w-0 flex flex-col gap-0.5">
              <div class="text-xs font-mono text-textPrimary flex items-center gap-1.5 flex-wrap">
                {#if lease.extra_daily_usd > 0}
                  <span>+{formatUsd(lease.extra_daily_usd)} daily</span>
                {/if}
                {#if lease.extra_session_usd > 0}
                  <span>+{formatUsd(lease.extra_session_usd)} session</span>
                {/if}
                <span class="gp-chip" data-tone="warn">{remaining ?? "expiring"}</span>
              </div>
              <div class="text-micro text-textMuted truncate">
                {lease.session_id ? `Session ${lease.session_id}` : "Global scope"}
                {#if lease.reason}
                  · {lease.reason}
                {/if}
              </div>
            </div>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-tone="danger"
              disabled={saving}
              onclick={() => handleRevokeOverride(lease.id)}
              data-testid="spend-override-revoke-btn"
            >
              <Trash2 size={11} />
              <span>Revoke</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </div>
</div>
