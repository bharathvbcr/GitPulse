<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, CheckCircle2, Coins, RefreshCw } from "@lucide/svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import {
    formatUsd,
    SPEND_BREAKERS_UPDATED_EVENT,
    spendApi,
    type SpendBreakerConfig,
    type SpendSummary,
  } from "../insights/spendHud";
  import { describeError } from "../ui/copy/describeFailure";
  import { isTauri } from "../platform";

  interface Props {
    active?: boolean;
    repoPath?: string | null;
    onSaved?: (config: SpendBreakerConfig) => void;
  }

  let { active = true, repoPath = null, onSaved }: Props = $props();

  let enabled = $state(false);
  let dailyCapText = $state("");
  let sessionCapText = $state("");
  let summary = $state<SpendSummary | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let savedNotice = $state<string | null>(null);

  let loadSeq = 0;

  function applyConfig(cfg: SpendBreakerConfig) {
    enabled = cfg.enabled;
    dailyCapText = cfg.daily_cap_usd !== null ? String(cfg.daily_cap_usd) : "";
    sessionCapText = cfg.session_cap_usd !== null ? String(cfg.session_cap_usd) : "";
  }

  function parseOptionalUsd(raw: string, label: string): { ok: true; value: number | null } | { ok: false; error: string } {
    const trimmed = raw.trim();
    if (!trimmed) return { ok: true, value: null };
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed) || parsed <= 0 || parsed > 100_000) {
      return { ok: false, error: `${label} must be a positive USD amount up to 100,000.` };
    }
    return { ok: true, value: parsed };
  }

  export async function load() {
    if (!isTauri() || !repoPath) {
      loading = false;
      return;
    }
    const mine = ++loadSeq;
    loading = true;
    error = null;
    try {
      const next = await spendApi.summary(repoPath);
      if (mine !== loadSeq) return;
      summary = next;
      applyConfig(next.breakers);
    } catch (cause) {
      if (mine !== loadSeq) return;
      error = describeError(cause, "settings");
    } finally {
      if (mine === loadSeq) loading = false;
    }
  }

  async function save() {
    if (saving) return;
    error = null;
    savedNotice = null;
    const daily = parseOptionalUsd(dailyCapText, "Daily spend cap");
    if (!daily.ok) {
      error = daily.error;
      return;
    }
    const session = parseOptionalUsd(sessionCapText, "Per-session spend cap");
    if (!session.ok) {
      error = session.error;
      return;
    }
    const payload: SpendBreakerConfig = {
      enabled,
      daily_cap_usd: daily.value,
      session_cap_usd: session.value,
    };
    saving = true;
    try {
      const saved = await spendApi.saveBreakers(payload);
      applyConfig(saved);
      savedNotice = saved.enabled
        ? "Spend circuit breakers saved and armed."
        : "Spend circuit breakers saved (disabled).";
      onSaved?.(saved);
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent(SPEND_BREAKERS_UPDATED_EVENT, { detail: saved }));
      }
      if (repoPath && isTauri()) {
        await load();
      }
    } catch (cause) {
      error = describeError(cause, "settings");
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    const isActive = active;
    const repo = repoPath;
    if (!isActive || !repo) return;
    untrack(() => {
      void load();
    });
  });
</script>

<div class="flex flex-col gap-3" data-testid="spend-breaker-settings">
  <div class="flex items-start justify-between gap-2">
    <div>
      <h3 class="gp-label flex items-center gap-1.5">
        <Coins size={13} class="shrink-0" />
        <span>Spend circuit breakers</span>
      </h3>
      <p class="text-micro text-textMuted mt-0.5">
        Enforce local daily and per-session AI spend caps. When armed and tripped, new agent runs and tool calls are refused fail-closed.
      </p>
    </div>
    {#if repoPath}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={loading || saving}
        onclick={() => void load()}
        data-testid="spend-breakers-refresh"
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    {/if}
  </div>

  {#if summary}
    <div class="flex flex-wrap items-center gap-2 text-micro font-mono text-textMuted" data-testid="spend-breakers-summary">
      <span class="gp-chip" data-tone={summary.breaker_status.tripped ? "danger" : summary.breaker_status.armed ? "accent" : "neutral"}>
        {#if summary.breaker_status.tripped}
          Tripped
        {:else if summary.breaker_status.armed}
          Armed
        {:else}
          Off
        {/if}
      </span>
      <span>Today: {formatUsd(summary.today_cost_usd)}</span>
      <span aria-hidden="true">·</span>
      <span>Month: {formatUsd(summary.month_cost_usd)}</span>
      {#if summary.breaker_status.reason}
        <span class="text-danger font-sans">{summary.breaker_status.reason}</span>
      {/if}
    </div>
  {/if}

  <SettingToggle
    label="Arm spend circuit breakers"
    description="Refuse new agent launches and PreToolUse tool calls once a daily or active session cap is reached, or if the spend ledger cannot be read."
    ariaLabel="Arm spend circuit breakers"
    checked={enabled}
    onchange={(next) => {
      enabled = next;
      savedNotice = null;
    }}
  />

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Daily cap (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.5"
        placeholder="No daily cap"
        class="gp-field"
        bind:value={dailyCapText}
        disabled={saving}
        data-testid="spend-daily-cap-input"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Per-session cap (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.25"
        placeholder="No per-session cap"
        class="gp-field"
        bind:value={sessionCapText}
        disabled={saving}
        data-testid="spend-session-cap-input"
      />
    </label>
  </div>

  <div class="flex items-center gap-2 flex-wrap">
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={saving}
      onclick={() => void save()}
      data-testid="spend-breakers-save"
    >
      {saving ? "Saving…" : "Save spend caps"}
    </button>
    {#if savedNotice}
      <span class="inline-flex items-center gap-1 text-micro text-ok" role="status" data-testid="spend-breakers-saved">
        <CheckCircle2 size={12} />
        <span>{savedNotice}</span>
      </span>
    {/if}
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="spend-breakers-error">
      <AlertTriangle size={13} class="shrink-0" />
      <span>{error}</span>
    </div>
  {/if}
</div>
