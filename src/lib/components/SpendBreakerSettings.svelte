<script lang="ts">
  /**
   * Local solo AI spend circuit breaker configuration (`spend-breakers.json`).
   *
   * Enforced locally by `waylode-hook` PreToolUse gates, workbench launch/follow-up
   * paths, and Mavi turn-end checks. Daily caps are evaluated per repository from
   * `.devcouncil/ledger.sqlite` and CLI transcript usage updates asynchronously.
   */
  import { AlertTriangle } from "@lucide/svelte";
  import { spendApi, type SpendBreakerConfig } from "../insights/spendHud";
  import { isTauri } from "../platform";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  let enabled = $state(true);
  let dailyCapText = $state("25");
  let sessionCapText = $state("5");
  let busy = $state(false);
  let error = $state("");
  let savedNotice = $state("");
  let loadedRepo = $state<string | null>(null);

  function parseOptionalUsd(raw: string): number | null | "invalid" {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const value = Number(trimmed);
    if (!Number.isFinite(value) || value <= 0 || value > 100_000) {
      return "invalid";
    }
    return value;
  }

  async function loadConfig(repo: string) {
    if (!isTauri() || !repo) return;
    try {
      const summary = await spendApi.summary(repo);
      enabled = summary.breakers.enabled;
      dailyCapText = summary.breakers.daily_cap_usd !== null ? String(summary.breakers.daily_cap_usd) : "";
      sessionCapText = summary.breakers.session_cap_usd !== null ? String(summary.breakers.session_cap_usd) : "";
    } catch {
      // Keep default values if the current repository has no readable ledger yet.
    }
  }

  $effect(() => {
    if (active && repoPath && repoPath !== loadedRepo) {
      loadedRepo = repoPath;
      void loadConfig(repoPath);
    }
  });

  async function save(nextEnabled = enabled) {
    const daily = parseOptionalUsd(dailyCapText);
    if (daily === "invalid") {
      error = "Daily USD cap must be empty or between $0.01 and $100,000.";
      return;
    }
    const session = parseOptionalUsd(sessionCapText);
    if (session === "invalid") {
      error = "Per-session USD cap must be empty or between $0.01 and $100,000.";
      return;
    }
    busy = true;
    error = "";
    savedNotice = "";
    const config: SpendBreakerConfig = {
      enabled: nextEnabled,
      daily_cap_usd: daily,
      session_cap_usd: session,
    };
    try {
      const saved = await spendApi.saveBreakers(config);
      enabled = saved.enabled;
      dailyCapText = saved.daily_cap_usd !== null ? String(saved.daily_cap_usd) : "";
      sessionCapText = saved.session_cap_usd !== null ? String(saved.session_cap_usd) : "";
      savedNotice = "Saved.";
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-2" data-testid="spend-breaker-settings">
  <SettingToggle
    label="Local AI spend circuit breakers"
    description="Blocks Claude PreToolUse tool calls, workbench run launches/follow-ups, and new Mavi turns when spend reaches a cap. Fails closed if the local ledger cannot be read while enabled."
    ariaLabel="Local AI spend circuit breakers"
    checked={enabled}
    disabled={busy}
    onchange={(next) => void save(next)}
  />

  <p class="text-textMuted text-micro leading-snug" data-testid="spend-breaker-scope-note">
    Daily caps in this mode are scoped per repository using that repository's local ledger
    (<code>.devcouncil/ledger.sqlite</code>). Session caps apply only to the matching active
    session (and Mavi enforces the per-session cap at turn end), so historical tripped sessions
    never lock out new sessions. CLI transcript usage updates asynchronously during transcript
    ingestion, so external CLI spend may lag behind real time.
  </p>

  {#if error}
    <div class="flex items-start gap-1.5 text-warn text-micro" data-testid="spend-breaker-error">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span>{error}</span>
    </div>
  {/if}

  <div class="flex flex-wrap items-end gap-2">
    <label class="flex flex-col gap-1 text-micro text-textSecondary">
      <span>Daily cap per repository (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.5"
        class="gp-field text-meta w-32 tabular-nums"
        data-size="sm"
        data-testid="spend-daily-cap-input"
        bind:value={dailyCapText}
        disabled={busy}
        placeholder="Off"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textSecondary">
      <span>Per-session cap (USD)</span>
      <input
        type="number"
        min="0.01"
        max="100000"
        step="0.5"
        class="gp-field text-meta w-32 tabular-nums"
        data-size="sm"
        data-testid="spend-session-cap-input"
        bind:value={sessionCapText}
        disabled={busy}
        placeholder="Off"
      />
    </label>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="spend-breaker-save"
      disabled={busy}
      onclick={() => void save(enabled)}
    >
      {busy ? "Saving…" : "Save caps"}
    </button>
    {#if savedNotice}
      <span class="text-micro text-textMuted" data-testid="spend-breaker-saved">{savedNotice}</span>
    {/if}
  </div>
</div>
