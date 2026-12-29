<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import Coins from "@lucide/svelte/icons/coins";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import SettingToggle from "./SettingToggle.svelte";
  import {
    formatUsd,
    parseOptionalUsd,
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
  let enforce = $state(false);
  // `<input type="number">` binds a number, or null once cleared.
  let dailyCapText = $state<string | number | null>("");
  let sessionCapText = $state<string | number | null>("");
  let summary = $state<SpendSummary | null>(null);
  let loading = $state(false);
  // The caps are only known once read back. Saving the blank form before that
  // would overwrite the stored caps with "off".
  let loaded = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  /** What is wrong with the saved settings, or with today's usage. */
  let problem = $state<string | null>(null);
  let summaryError = $state<string | null>(null);
  let savedNotice = $state<string | null>(null);

  let loadSeq = 0;

  function applyConfig(cfg: SpendBreakerConfig) {
    enabled = cfg.enabled;
    enforce = cfg.enforce;
    dailyCapText = cfg.daily_cap_usd !== null ? String(cfg.daily_cap_usd) : "";
    sessionCapText = cfg.session_cap_usd !== null ? String(cfg.session_cap_usd) : "";
  }

  export async function load() {
    if (!isTauri()) {
      loading = false;
      return;
    }
    const mine = ++loadSeq;
    loading = true;
    error = null;
    summaryError = null;
    try {
      // The caps first and on their own, so they can be changed, and stopping
      // agents turned off, with no repository open or its usage unreadable.
      const saved = await spendApi.breakers();
      if (mine !== loadSeq) return;
      applyConfig(saved.config);
      problem = saved.problem ?? null;
      loaded = true;
      if (!repoPath) {
        summary = null;
        return;
      }
      try {
        const next = await spendApi.summary(repoPath);
        if (mine === loadSeq) summary = next;
      } catch (cause) {
        if (mine !== loadSeq) return;
        summary = null;
        summaryError = describeError(cause, "settings");
      }
    } catch (cause) {
      if (mine !== loadSeq) return;
      error = describeError(cause, "settings");
    } finally {
      if (mine === loadSeq) loading = false;
    }
  }

  async function save() {
    if (saving || !loaded) return;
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
      enforce,
    };
    saving = true;
    try {
      const saved = await spendApi.saveBreakers(payload);
      applyConfig(saved);
      savedNotice = !saved.enabled
        ? "Spend circuit breakers saved (disabled)."
        : saved.enforce && (saved.daily_cap_usd !== null || saved.session_cap_usd !== null)
          ? "Saved. Agents stop at these caps."
          : "Spend circuit breakers saved and armed.";
      onSaved?.(saved);
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent(SPEND_BREAKERS_UPDATED_EVENT, { detail: saved }));
      }
      if (isTauri()) {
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
    void repoPath;
    if (!isActive) return;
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
        Local daily and per-session AI spend caps, counted from this repository's usage today. When armed and reached, the live spend indicator turns red.{#if !(enabled && enforce)}{" "}Nothing is blocked.{/if}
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
    description="Flag the live spend indicator once today's spend reaches the daily cap, or one session's spend today reaches the per-session cap."
    ariaLabel="Arm spend circuit breakers"
    checked={enabled}
    disabled={!loaded}
    onchange={(next) => {
      enabled = next;
      savedNotice = null;
    }}
  />

  <SettingToggle
    label="Stop agents at these caps"
    description="Off by default. On, Waylode refuses new agent runs and follow-ups, and an agent's commands and file edits, once a cap is reached, even in bypass mode. A terminal you open yourself still opens; its agent is stopped at its next command or edit, if it runs Waylode's hooks. Costs are list-price estimates from usage read so far, for this repository today, so a subscription may show more than you pay and an agent can overshoot. If the usage record can't be read, agents are stopped too, and told why."
    checked={enforce}
    disabled={!loaded || !enabled}
    onchange={(next) => {
      enforce = next;
      savedNotice = null;
    }}
  />

  {#if enabled && enforce}
    <p class="text-micro text-textMuted leading-relaxed" data-testid="spend-breakers-manvi">
      Waylode also gives these caps to Manvi for its own Claude calls. Manvi keeps a separate count, and an older Manvi may ignore them. A change applies when its current runs end, or when Waylode next starts it.
    </p>
  {/if}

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
        disabled={saving || !loaded}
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
        disabled={saving || !loaded}
        data-testid="spend-session-cap-input"
      />
    </label>
  </div>

  {#if !repoPath}
    <p class="text-micro text-textMuted" data-testid="spend-breakers-no-repo">
      Open a repository to see what was spent today.
    </p>
  {/if}

  <div class="flex items-center gap-2 flex-wrap">
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={saving || !loaded}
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

  {#if problem}
    <div class="gp-notice" data-tone="warn" role="status" data-testid="spend-breakers-problem">
      <AlertTriangle size={13} class="shrink-0" />
      <span>{problem}</span>
    </div>
  {/if}

  {#if summaryError}
    <div class="gp-notice" data-tone="warn" role="status" data-testid="spend-breakers-usage-error">
      <AlertTriangle size={13} class="shrink-0" />
      <span>Today's usage couldn't be read: {summaryError}</span>
    </div>
  {/if}

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="spend-breakers-error">
      <AlertTriangle size={13} class="shrink-0" />
      <span>{error}</span>
    </div>
  {/if}
</div>
