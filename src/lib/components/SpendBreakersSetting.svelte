<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, Check, Clock, Coins, RotateCcw, ShieldCheck, X } from "@lucide/svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import {
    computeDailySnoozeUntilUtc,
    formatUsd,
    isDailyOverrideActive,
    nextDailyOverrideExpiryDelayMs,
    SPEND_BREAKER_DEFAULTS,
    SPEND_BREAKER_MAX_USD,
    SPEND_BREAKERS_UPDATED_EVENT,
    spendApi,
    validateSpendCapInput,
    type SpendBreakerConfig,
    type SpendSummary,
  } from "../insights/spendHud";
  import { isTauri } from "../platform";
  import { formatError } from "../ui/formatError";

  let {
    active = true,
    repoPath = null,
    initialSummary = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
    initialSummary?: SpendSummary | null;
  } = $props();

  let summary = $state<SpendSummary | null>(untrack(() => initialSummary));
  let config = $state<SpendBreakerConfig>(
    untrack(() => initialSummary?.breakers ?? { ...SPEND_BREAKER_DEFAULTS }),
  );
  let enabled = $state<boolean>(untrack(() => (initialSummary?.breakers ?? SPEND_BREAKER_DEFAULTS).enabled));
  let dailyCapInput = $state<string>(
    untrack(() => {
      const cap = (initialSummary?.breakers ?? SPEND_BREAKER_DEFAULTS).daily_cap_usd;
      return cap === null ? "" : String(cap);
    }),
  );
  let sessionCapInput = $state<string>(
    untrack(() => {
      const cap = (initialSummary?.breakers ?? SPEND_BREAKER_DEFAULTS).session_cap_usd;
      return cap === null ? "" : String(cap);
    }),
  );

  let loading = $state(false);
  let loaded = $state<boolean>(untrack(() => initialSummary !== null || !isTauri()));
  let loadedRepo = $state<string | null>(untrack(() => (initialSummary ? repoPath : null)));
  let loadFailed = $state(false);
  let saving = $state(false);
  let validationError = $state<string | null>(null);
  let saveError = $state<string | null>(null);
  let saveNotice = $state<string | null>(null);
  let nowMs = $state<number>(Date.now());
  let fetchSeq = 0;

  function applyConfig(next: SpendBreakerConfig) {
    config = {
      enabled: next.enabled,
      daily_cap_usd: next.daily_cap_usd,
      session_cap_usd: next.session_cap_usd,
      ...(next.daily_override_until_utc ? { daily_override_until_utc: next.daily_override_until_utc } : {}),
      waived_sessions: [...(next.waived_sessions ?? [])],
    };
    enabled = config.enabled;
    dailyCapInput = config.daily_cap_usd === null ? "" : String(config.daily_cap_usd);
    sessionCapInput = config.session_cap_usd === null ? "" : String(config.session_cap_usd);
    nowMs = Date.now();
  }

  async function loadSummary(repo: string) {
    if (!isTauri() || !repo) return;
    const mine = ++fetchSeq;
    loading = true;
    loadFailed = false;
    saveError = null;
    try {
      const next = await spendApi.summary(repo);
      if (mine !== fetchSeq || repoPath !== repo) return;
      summary = next;
      loadedRepo = repo;
      loaded = true;
      applyConfig(next.breakers);
    } catch (err) {
      if (mine === fetchSeq && repoPath === repo) {
        loadFailed = true;
        saveError = formatError(err);
      }
    } finally {
      if (mine === fetchSeq) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const repo = repoPath;
    if (!repo) {
      untrack(() => {
        ++fetchSeq;
        summary = null;
        loadedRepo = null;
        loading = false;
        loadFailed = false;
        if (isTauri() && !initialSummary) {
          loaded = false;
        }
      });
      return;
    }
    untrack(() => {
      if (repo !== loadedRepo) {
        summary = null;
        if (isTauri()) {
          loaded = false;
          loadFailed = false;
        }
      }
    });
    if (!active) return;
    untrack(() => {
      void loadSummary(repo);
    });
  });

  $effect(() => {
    const until = config.daily_override_until_utc;
    const isActive = active;
    const repo = repoPath;
    if (!until) return;
    const delay = nextDailyOverrideExpiryDelayMs({ daily_override_until_utc: until }, Date.now());
    if (delay === null) return;
    const timer = setTimeout(() => {
      nowMs = Date.now();
      if (isActive && repo && isTauri()) {
        void loadSummary(repo);
      }
    }, delay);
    return () => clearTimeout(timer);
  });

  const controlsDisabled = $derived(saving || loading || !loaded);
  const dailyOverrideActive = $derived(isDailyOverrideActive(config, nowMs));
  const waivedSessions = $derived(config.waived_sessions ?? []);
  const trippedSessions = $derived(summary?.breaker_status.tripped_sessions ?? []);
  const hasAnyOverride = $derived(dailyOverrideActive || waivedSessions.length > 0);

  const sessionCostById = $derived.by(() => {
    const map = new Map<string, number>();
    for (const row of summary?.sessions ?? []) {
      map.set(row.session_id, row.cost_usd);
    }
    return map;
  });

  const statusBadge = $derived.by(() => {
    if (!enabled) return { label: "Off", tone: "muted" as const };
    if (summary?.breaker_status.tripped) return { label: "Tripped", tone: "danger" as const };
    if (dailyOverrideActive || waivedSessions.length > 0) {
      return { label: "Override active", tone: "warn" as const };
    }
    return { label: "Armed", tone: "success" as const };
  });

  function formatUtcShort(iso: string): string {
    const parsed = Date.parse(iso);
    if (!Number.isFinite(parsed)) return iso;
    return `${new Date(parsed).toISOString().slice(0, 16).replace("T", " ")} UTC`;
  }

  function parseValidatedCaps(): { daily: number | null; session: number | null } | null {
    const daily = validateSpendCapInput(dailyCapInput, "Daily USD cap");
    if (daily.error) {
      validationError = daily.error;
      return null;
    }
    const session = validateSpendCapInput(sessionCapInput, "Per-session USD cap");
    if (session.error) {
      validationError = session.error;
      return null;
    }
    validationError = null;
    return { daily: daily.value, session: session.value };
  }

  async function persistConfig(next: SpendBreakerConfig, notice: string) {
    if (!loaded) return;
    const targetRepo = repoPath;
    // Invalidate any earlier in-flight loadSummary call so a late response
    // cannot overwrite the settings we are about to save.
    ++fetchSeq;
    saving = true;
    saveError = null;
    saveNotice = null;
    try {
      const saved = await spendApi.saveBreakers(next);
      applyConfig(saved);
      saveNotice = notice;
      if (targetRepo && isTauri()) {
        const refreshSeq = ++fetchSeq;
        try {
          const refreshed = await spendApi.summary(targetRepo);
          if (refreshSeq === fetchSeq && repoPath === targetRepo) {
            summary = refreshed;
            loadedRepo = targetRepo;
            nowMs = Date.now();
          }
        } catch {
          // Keep saved config even if summary refresh fails.
        }
      }
      if (typeof window !== "undefined") {
        window.dispatchEvent(new CustomEvent(SPEND_BREAKERS_UPDATED_EVENT));
      }
    } catch (err) {
      saveError = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function saveCaps(event?: Event) {
    event?.preventDefault();
    const caps = parseValidatedCaps();
    if (!caps) return;
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        ...(config.daily_override_until_utc ? { daily_override_until_utc: config.daily_override_until_utc } : {}),
        waived_sessions: [...waivedSessions],
      },
      "Spend breaker settings saved.",
    );
  }

  async function toggleEnabled(nextEnabled: boolean) {
    if (!loaded) return;
    const caps = parseValidatedCaps();
    if (!caps) return;
    await persistConfig(
      {
        enabled: nextEnabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        ...(config.daily_override_until_utc ? { daily_override_until_utc: config.daily_override_until_utc } : {}),
        waived_sessions: [...waivedSessions],
      },
      nextEnabled ? "Spend breakers enabled." : "Spend breakers paused.",
    );
  }

  async function snoozeDaily(mode: "1h" | "utc_day") {
    const caps = parseValidatedCaps();
    if (!caps) return;
    const until = computeDailySnoozeUntilUtc(mode);
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        daily_override_until_utc: until,
        waived_sessions: [...waivedSessions],
      },
      mode === "1h" ? "Daily cap snoozed for 1 hour." : "Daily cap snoozed for the rest of the UTC day.",
    );
  }

  async function clearDailySnooze() {
    const caps = parseValidatedCaps();
    if (!caps) return;
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        waived_sessions: [...waivedSessions],
      },
      "Daily cap snooze cleared.",
    );
  }

  async function waiveSession(sessionId: string) {
    const caps = parseValidatedCaps();
    if (!caps) return;
    const nextWaived = waivedSessions.includes(sessionId)
      ? [...waivedSessions]
      : [...waivedSessions, sessionId];
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        ...(config.daily_override_until_utc ? { daily_override_until_utc: config.daily_override_until_utc } : {}),
        waived_sessions: nextWaived,
      },
      `Session ${sessionId} waived.`,
    );
  }

  async function revokeSessionWaiver(sessionId: string) {
    const caps = parseValidatedCaps();
    if (!caps) return;
    const nextWaived = waivedSessions.filter((id) => id !== sessionId);
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        ...(config.daily_override_until_utc ? { daily_override_until_utc: config.daily_override_until_utc } : {}),
        waived_sessions: nextWaived,
      },
      `Waiver revoked for ${sessionId}.`,
    );
  }

  async function clearAllOverrides() {
    const caps = parseValidatedCaps();
    if (!caps) return;
    await persistConfig(
      {
        enabled,
        daily_cap_usd: caps.daily,
        session_cap_usd: caps.session,
        waived_sessions: [],
      },
      "All active overrides cleared.",
    );
  }

  async function restoreDefaults() {
    validationError = null;
    await persistConfig(
      {
        ...SPEND_BREAKER_DEFAULTS,
        waived_sessions: [],
      },
      "Default spend breakers ($25 daily / $5 session) restored.",
    );
  }
</script>

<div class="flex flex-col gap-3" data-testid="spend-breakers-card">
  <div class="flex items-start justify-between gap-3 flex-wrap">
    <div>
      <div class="flex items-center gap-2">
        <Coins size={14} class="text-textMuted shrink-0" />
        <h3 class="gp-label">Spend circuit breakers</h3>
        <span
          class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-micro font-medium border {statusBadge.tone === 'danger'
            ? 'bg-danger/15 text-danger border-danger/35'
            : statusBadge.tone === 'warn'
              ? 'bg-warn/15 text-warn border-warn/35'
              : statusBadge.tone === 'success'
                ? 'bg-ok/15 text-ok border-ok/35'
                : 'bg-surfaceHover/60 text-textMuted border-edge'}"
          data-testid="spend-breakers-status"
        >
          {statusBadge.label}
        </span>
      </div>
      <p class="text-textMuted text-micro mt-1">
        Local USD runaway protection stored in <code>spend-breakers.json</code>. Zero network calls.
      </p>
    </div>

    {#if summary}
      <div class="flex items-center gap-3 font-mono text-micro tabular-nums text-textMuted" data-testid="spend-breakers-totals">
        <span>Today: <strong class="text-textPrimary">{formatUsd(summary.today_cost_usd)}</strong></span>
        <span aria-hidden="true">·</span>
        <span>Month: <strong class="text-textPrimary">{formatUsd(summary.month_cost_usd)}</strong></span>
      </div>
    {:else if !repoPath}
      <span class="text-micro text-textMuted">Open a repository to load and edit spend breakers.</span>
    {:else if loading}
      <span class="text-micro text-textMuted">Loading spend…</span>
    {:else if loadFailed}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="spend-breakers-retry-btn"
        onclick={() => repoPath && void loadSummary(repoPath)}
      >
        Try again
      </button>
    {/if}
  </div>

  {#if summary?.breaker_status.tripped && summary.breaker_status.reason}
    <div
      class="flex items-start gap-2 rounded-lg p-2.5 bg-danger/10 border border-danger/35 text-danger text-micro"
      data-testid="spend-breakers-tripped-banner"
    >
      <AlertTriangle size={13} class="shrink-0 mt-0.5" />
      <span>{summary.breaker_status.reason}</span>
    </div>
  {/if}

  <SettingToggle
    label="Enforce local AI spend caps"
    description="Blocks agent PreToolUse hooks when today's spend or an individual session reaches its USD cap."
    ariaLabel="Enforce local AI spend caps"
    checked={enabled}
    disabled={controlsDisabled}
    onchange={(next) => void toggleEnabled(next)}
  />

  <form class="flex flex-col gap-3" onsubmit={(e) => void saveCaps(e)} novalidate>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <div class="flex flex-col gap-1">
        <label class="text-textPrimary text-meta font-medium" for="gp-spend-daily-cap">
          Daily cap (USD)
        </label>
        <div class="flex items-center gap-1.5">
          <input
            id="gp-spend-daily-cap"
            type="number"
            inputmode="decimal"
            min="0.01"
            max={SPEND_BREAKER_MAX_USD}
            step="0.5"
            placeholder="Unbounded"
            class="gp-field text-meta font-mono tabular-nums flex-1 min-w-0"
            data-size="sm"
            data-testid="spend-daily-cap-input"
            disabled={controlsDisabled}
            value={dailyCapInput}
            oninput={(e) => {
              dailyCapInput = (e.currentTarget as HTMLInputElement).value;
              validationError = null;
              saveNotice = null;
            }}
          />
          {#if dailyCapInput.trim().length > 0}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={controlsDisabled}
              aria-label="Clear daily cap"
              data-testid="spend-daily-cap-clear"
              onclick={() => {
                dailyCapInput = "";
                validationError = null;
              }}
            >
              Unbound
            </button>
          {/if}
        </div>
        <span class="text-textMuted text-micro">Leave blank for no daily limit. Default: $25.</span>
      </div>

      <div class="flex flex-col gap-1">
        <label class="text-textPrimary text-meta font-medium" for="gp-spend-session-cap">
          Per-session cap (USD)
        </label>
        <div class="flex items-center gap-1.5">
          <input
            id="gp-spend-session-cap"
            type="number"
            inputmode="decimal"
            min="0.01"
            max={SPEND_BREAKER_MAX_USD}
            step="0.5"
            placeholder="Unbounded"
            class="gp-field text-meta font-mono tabular-nums flex-1 min-w-0"
            data-size="sm"
            data-testid="spend-session-cap-input"
            disabled={controlsDisabled}
            value={sessionCapInput}
            oninput={(e) => {
              sessionCapInput = (e.currentTarget as HTMLInputElement).value;
              validationError = null;
              saveNotice = null;
            }}
          />
          {#if sessionCapInput.trim().length > 0}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={controlsDisabled}
              aria-label="Clear per-session cap"
              data-testid="spend-session-cap-clear"
              onclick={() => {
                sessionCapInput = "";
                validationError = null;
              }}
            >
              Unbound
            </button>
          {/if}
        </div>
        <span class="text-textMuted text-micro">Leave blank for no session limit. Default: $5.</span>
      </div>
    </div>

    {#if validationError}
      <div class="flex items-start gap-1.5 text-danger text-micro" role="alert" data-testid="spend-breakers-validation-error">
        <AlertTriangle size={12} class="shrink-0 mt-px" />
        <span>{validationError}</span>
      </div>
    {/if}

    {#if saveError}
      <div class="flex items-start gap-1.5 text-danger text-micro" role="alert" data-testid="spend-breakers-save-error">
        <AlertTriangle size={12} class="shrink-0 mt-px" />
        <span>{saveError}</span>
      </div>
    {/if}

    {#if saveNotice}
      <div class="flex items-center gap-1.5 text-ok text-micro" data-testid="spend-breakers-save-notice">
        <Check size={12} class="shrink-0" />
        <span>{saveNotice}</span>
      </div>
    {/if}

    <div class="flex items-center gap-2 flex-wrap">
      <button
        type="submit"
        class="gp-btn"
        data-size="sm"
        data-variant="primary"
        disabled={controlsDisabled}
        data-testid="spend-breakers-save-btn"
      >
        {saving ? "Saving…" : "Save caps"}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={controlsDisabled}
        data-testid="spend-breakers-restore-btn"
        onclick={() => void restoreDefaults()}
      >
        <RotateCcw size={12} />
        Restore defaults
      </button>
    </div>
  </form>

  <div class="rounded-lg bg-background/40 p-3 flex flex-col gap-2.5" data-testid="spend-breakers-overrides">
    <div class="flex items-center justify-between gap-2 flex-wrap">
      <div class="flex items-center gap-1.5">
        <Clock size={12} class="text-textMuted shrink-0" />
        <span class="text-textPrimary text-meta font-medium">Timed overrides &amp; session waivers</span>
      </div>
      {#if hasAnyOverride}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={controlsDisabled}
          data-testid="spend-breakers-clear-overrides-btn"
          onclick={() => void clearAllOverrides()}
        >
          Clear all overrides
        </button>
      {/if}
    </div>

    <p class="text-textMuted text-micro">
      Resume blocked work temporarily without turning off global caps. Daily snoozes expire automatically on UTC time.
    </p>

    <div class="flex items-center gap-2 flex-wrap">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={controlsDisabled || !enabled}
        data-testid="spend-snooze-1h-btn"
        onclick={() => void snoozeDaily("1h")}
      >
        Snooze daily 1h
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={controlsDisabled || !enabled}
        data-testid="spend-snooze-day-btn"
        onclick={() => void snoozeDaily("utc_day")}
      >
        Snooze rest of UTC day
      </button>
      {#if dailyOverrideActive && config.daily_override_until_utc}
        <div
          class="inline-flex items-center gap-1.5 rounded px-2 py-1 bg-warn/15 border border-warn/35 text-warn text-micro font-mono"
          data-testid="spend-daily-override-badge"
        >
          <span>Daily snoozed until {formatUtcShort(config.daily_override_until_utc)}</span>
          <button
            type="button"
            class="hover:text-textPrimary transition-colors cursor-pointer"
            aria-label="Clear daily snooze"
            data-testid="spend-daily-override-clear-btn"
            disabled={controlsDisabled}
            onclick={() => void clearDailySnooze()}
          >
            <X size={12} />
          </button>
        </div>
      {/if}
    </div>

    {#if trippedSessions.length > 0}
      <div class="flex flex-col gap-1.5" data-testid="spend-tripped-sessions">
        <span class="text-micro font-medium text-danger">Tripped sessions</span>
        {#each trippedSessions as sid (sid)}
          {@const cost = sessionCostById.get(sid)}
          <div class="flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 bg-danger/10 border border-danger/35">
            <div class="flex items-center gap-2 min-w-0 font-mono text-micro">
              <span class="truncate text-textPrimary" title={sid}>{sid}</span>
              {#if cost !== undefined}
                <span class="text-danger tabular-nums shrink-0">{formatUsd(cost)}</span>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={controlsDisabled}
              data-testid={`spend-waive-session-${sid}`}
              onclick={() => void waiveSession(sid)}
            >
              Waive session
            </button>
          </div>
        {/each}
      </div>
    {/if}

    {#if waivedSessions.length > 0}
      <div class="flex flex-col gap-1.5" data-testid="spend-waived-sessions">
        <span class="text-micro font-medium text-textPrimary">Waived sessions</span>
        {#each waivedSessions as sid (sid)}
          {@const cost = sessionCostById.get(sid)}
          <div class="flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 bg-background/40 border border-edge">
            <div class="flex items-center gap-2 min-w-0 font-mono text-micro">
              <ShieldCheck size={12} class="text-warn shrink-0" />
              <span class="truncate text-textPrimary" title={sid}>{sid}</span>
              {#if cost !== undefined}
                <span class="text-textMuted tabular-nums shrink-0">{formatUsd(cost)}</span>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={controlsDisabled}
              data-testid={`spend-revoke-waiver-${sid}`}
              onclick={() => void revokeSessionWaiver(sid)}
            >
              Revoke waiver
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>
</div>
