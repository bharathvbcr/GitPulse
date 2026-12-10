<script lang="ts">
  import { TriangleAlert, ShieldAlert, ShieldCheck, ShieldOff, X } from "@lucide/svelte";
  import {
    formatRemainingWaiver,
    formatUsd,
    notifySpendBreakersChanged,
    SPEND_BREAKERS_CHANGED_EVENT,
    spendApi,
    validateCapUsdInput,
    type SpendBreakerAuditEvent,
    type SpendBreakerConfig,
    type SpendSummary,
  } from "../insights/spendHud";
  import { isTauri } from "../platform";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
    repoPath = null,
    initialSummary = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
    initialSummary?: SpendSummary | null;
  } = $props();

  let summary = $state<SpendSummary | null>(null);
  let enabled = $state(true);
  let dailyCapInput = $state("25");
  let sessionCapInput = $state("5");
  let busy = $state(false);
  let revokingId = $state<string | null>(null);
  let error = $state("");
  let savedNote = $state("");
  let hydrated = false;

  const activeSummary = $derived(summary ?? initialSummary);

  function hydrateFromConfig(cfg: SpendBreakerConfig) {
    enabled = cfg.enabled;
    dailyCapInput = cfg.daily_cap_usd !== null ? String(cfg.daily_cap_usd) : "";
    sessionCapInput = cfg.session_cap_usd !== null ? String(cfg.session_cap_usd) : "";
  }

  async function loadSummary(repo: string | null) {
    if (!isTauri() || !repo) return;
    try {
      const next = await spendApi.summary(repo);
      summary = next;
      hydrateFromConfig(next.breakers);
      error = "";
    } catch (err) {
      error = formatError(err);
    }
  }

  $effect(() => {
    if (!hydrated && initialSummary) {
      hydrated = true;
      summary = initialSummary;
      hydrateFromConfig(initialSummary.breakers);
    }
  });

  $effect(() => {
    if (!active) return;
    void loadSummary(repoPath);
  });

  $effect(() => {
    if (typeof window === "undefined") return;
    const onChanged = () => {
      if (active) void loadSummary(repoPath);
    };
    window.addEventListener(SPEND_BREAKERS_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(SPEND_BREAKERS_CHANGED_EVENT, onChanged);
  });

  const activeWaivers = $derived(
    activeSummary?.breaker_status.active_waivers ?? activeSummary?.breakers.active_waivers ?? [],
  );
  const recentAudit = $derived(activeSummary?.recent_audit_events ?? []);

  async function saveCaps() {
    const daily = validateCapUsdInput(dailyCapInput);
    if (daily.error) {
      error = `Daily cap: ${daily.error}`;
      return;
    }
    const session = validateCapUsdInput(sessionCapInput);
    if (session.error) {
      error = `Session cap: ${session.error}`;
      return;
    }

    busy = true;
    error = "";
    savedNote = "";
    try {
      const nextCfg: SpendBreakerConfig = {
        enabled,
        daily_cap_usd: daily.value,
        session_cap_usd: session.value,
        active_waivers: activeWaivers,
      };
      const saved = await spendApi.saveBreakers(nextCfg, repoPath);
      hydrateFromConfig(saved);
      notifySpendBreakersChanged({ repoPath });
      await loadSummary(repoPath);
      savedNote = "Saved locally and logged to repository ledger.";
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function revokeWaiver(waiverId: string) {
    revokingId = waiverId;
    error = "";
    savedNote = "";
    try {
      await spendApi.revokeWaiver(waiverId, repoPath);
      notifySpendBreakersChanged({ repoPath });
      await loadSummary(repoPath);
      savedNote = "Waiver revoked and logged to repository ledger.";
    } catch (err) {
      error = formatError(err);
    } finally {
      revokingId = null;
    }
  }

  function formatAuditLabel(ev: SpendBreakerAuditEvent): string {
    if (ev.action === "spend.breaker_waived") return "Waiver granted";
    if (ev.action === "spend.breaker_waiver_revoked") return "Waiver revoked";
    if (ev.action === "spend.breaker_updated") return "Caps updated";
    return ev.action;
  }

  function formatAuditDetail(ev: SpendBreakerAuditEvent): string {
    if (!ev.detail_json) return ev.session_id ? `Session ${ev.session_id}` : "";
    try {
      const parsed = JSON.parse(ev.detail_json) as Record<string, unknown>;
      if (ev.action === "spend.breaker_updated") {
        const d = typeof parsed.daily_cap_usd === "number" ? formatUsd(parsed.daily_cap_usd) : "off";
        const s = typeof parsed.session_cap_usd === "number" ? formatUsd(parsed.session_cap_usd) : "off";
        return `Daily ${d} · Session ${s}`;
      }
      const parts: string[] = [];
      if (parsed.scope === "session" && typeof parsed.session_id === "string") {
        parts.push(`Session ${parsed.session_id}`);
      } else if (typeof parsed.temp_cap_delta_usd === "number") {
        parts.push(`+${formatUsd(parsed.temp_cap_delta_usd)} daily`);
      } else if (parsed.scope === "daily") {
        parts.push("Daily snooze");
      }
      if (typeof parsed.reason === "string" && parsed.reason.trim()) {
        parts.push(parsed.reason.trim());
      }
      return parts.join(" · ");
    } catch {
      return "";
    }
  }

  /**
   * The per-repository ledger file the daily caps read, shown verbatim as a path.
   * It is a file name (code), not copy, so it lives here rather than in prose.
   */
  const LEDGER_FILE = ".devcouncil/ledger.sqlite";
</script>

<div class="flex flex-col gap-3" data-testid="spend-breakers-settings">
  <div class="flex items-start justify-between gap-2 flex-wrap">
    <div>
      <h3 class="gp-label">Spend breakers</h3>
      <p class="text-micro text-textMuted mt-0.5">
        Local USD runaway circuit breakers for solo sessions. Every cap change and temporary waiver is recorded in the repository ledger.
      </p>
    </div>
    {#if activeSummary}
      <span
        class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-micro font-medium {activeSummary.breaker_status.tripped
          ? 'bg-danger/15 text-danger border border-danger/35'
          : activeSummary.breaker_status.waived
            ? 'bg-info/15 text-info border border-info/35'
            : activeSummary.breaker_status.armed
              ? 'bg-ok/15 text-ok border border-ok/35'
              : 'bg-surfaceHover text-textMuted'}"
        data-testid="spend-settings-status-badge"
      >
        {#if activeSummary.breaker_status.tripped}
          <ShieldAlert size={11} aria-hidden="true" />
          <span>Tripped</span>
        {:else if activeSummary.breaker_status.waived}
          <ShieldOff size={11} aria-hidden="true" />
          <span>Waived</span>
        {:else if activeSummary.breaker_status.armed}
          <ShieldCheck size={11} aria-hidden="true" />
          <span>Armed</span>
        {:else}
          <span>Off</span>
        {/if}
      </span>
    {/if}
  </div>

  <SettingToggle
    label="Enable solo spend circuit breakers"
    description="Blocks new agent tool calls when daily or per-session spend reaches the caps below unless an active temporary waiver is in place."
    ariaLabel="Enable solo spend circuit breakers"
    checked={enabled}
    disabled={busy}
    onchange={(next) => {
      enabled = next;
    }}
  />

  <p class="text-textMuted text-micro leading-snug" data-testid="spend-breaker-scope-note">
    Enforced by agent tool-call hooks, workbench run launches and follow-ups, and new Mavi turns,
    and fails closed if the local ledger cannot be read while enabled. Daily caps are scoped per
    repository using that repository's local ledger (<code>{LEDGER_FILE}</code>).
    Session caps apply only to the matching active session, so a historical tripped session
    never locks out new sessions. CLI transcript usage updates asynchronously during transcript
    ingestion, so external CLI spend may lag behind real time.
  </p>

  <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
    <label class="flex flex-col gap-1 text-micro">
      <span class="font-medium text-textPrimary">Daily cap (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.01"
        bind:value={dailyCapInput}
        disabled={busy}
        placeholder="25.00 (blank = unlimited)"
        class="gp-field text-xs tabular-nums"
        data-testid="spend-daily-cap-input"
      />
      <span class="text-faint">Range $0.01 – $100,000. Leave blank to disable daily cap.</span>
    </label>

    <label class="flex flex-col gap-1 text-micro">
      <span class="font-medium text-textPrimary">Per-session cap (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.01"
        bind:value={sessionCapInput}
        disabled={busy}
        placeholder="5.00 (blank = unlimited)"
        class="gp-field text-xs tabular-nums"
        data-testid="spend-session-cap-input"
      />
      <span class="text-faint">Range $0.01 – $100,000. Leave blank to disable per-session cap.</span>
    </label>
  </div>

  <div class="flex items-center gap-2 flex-wrap">
    <button
      type="button"
      class="gp-btn gp-btn-primary"
      data-size="sm"
      disabled={busy}
      onclick={() => void saveCaps()}
      data-testid="spend-breakers-save-btn"
    >
      {busy ? "Saving…" : "Save spend caps"}
    </button>
    {#if activeSummary}
      <span class="text-micro text-textMuted tabular-nums">
        Today: {formatUsd(activeSummary.today_cost_usd)} · Month: {formatUsd(activeSummary.month_cost_usd)}
      </span>
    {/if}
  </div>

  {#if error}
    <div
      class="flex items-start gap-1.5 rounded border border-danger/35 bg-danger/10 px-2.5 py-1.5 text-micro text-danger"
      role="alert"
      data-testid="spend-breakers-error"
    >
      <TriangleAlert size={12} class="shrink-0 mt-0.5" aria-hidden="true" />
      <span>{error}</span>
    </div>
  {/if}

  {#if savedNote}
    <p class="text-micro text-ok" role="status" data-testid="spend-breakers-saved">
      {savedNote}
    </p>
  {/if}

  {#if activeWaivers.length > 0}
    <div class="rounded-lg border border-info/35 bg-info/10 p-2.5 flex flex-col gap-2" data-testid="spend-settings-active-waivers">
      <div class="text-micro font-semibold text-info">
        Active waivers ({activeWaivers.length})
      </div>
      <ul class="flex flex-col gap-1.5">
        {#each activeWaivers as waiver (waiver.id)}
          <li class="flex items-center justify-between gap-2 rounded bg-surface px-2 py-1.5 text-micro">
            <div class="min-w-0">
              <div class="font-medium text-textPrimary truncate">
                {#if waiver.scope === "session"}
                  Session {waiver.session_id}
                {:else if waiver.temp_cap_delta_usd}
                  Daily +{formatUsd(waiver.temp_cap_delta_usd)}
                {:else}
                  Daily cap snoozed
                {/if}
                <span class="text-info font-mono ml-1.5">{formatRemainingWaiver(waiver.expires_at_utc)}</span>
              </div>
              {#if waiver.reason}
                <div class="text-textMuted truncate">{waiver.reason}</div>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn shrink-0 inline-flex items-center gap-1"
              data-size="sm"
              disabled={revokingId === waiver.id}
              onclick={() => void revokeWaiver(waiver.id)}
              data-testid="spend-settings-revoke-waiver"
            >
              <X size={11} aria-hidden="true" />
              <span>{revokingId === waiver.id ? "Revoking…" : "Revoke waiver"}</span>
            </button>
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if recentAudit.length > 0}
    <div class="flex flex-col gap-1.5" data-testid="spend-settings-audit-history">
      <div class="text-micro font-medium text-textMuted">Recent override &amp; cap history (local ledger)</div>
      <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
        {#each recentAudit as ev (ev.id)}
          {@const detail = formatAuditDetail(ev)}
          <li class="flex items-center justify-between gap-2 rounded bg-surfaceHover/60 px-2 py-1 text-micro">
            <div class="min-w-0 truncate">
              <span class="font-medium text-textPrimary">{formatAuditLabel(ev)}</span>
              {#if detail}
                <span class="text-textMuted"> · {detail}</span>
              {/if}
            </div>
            <span class="font-mono text-faint shrink-0 tabular-nums">{ev.ts_utc.slice(0, 16).replace("T", " ")}Z</span>
          </li>
        {/each}
      </ul>
    </div>
  {/if}
</div>
