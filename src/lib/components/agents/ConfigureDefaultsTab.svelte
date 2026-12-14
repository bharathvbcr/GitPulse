<script lang="ts">
  /**
   * Host-scoped AgentDefaults controls surfaced inside Agents -> Configure,
   * reusing the canonical Settings controls with deep links back to full host
   * settings in SettingsModal.
   */
  import { ExternalLink, SlidersHorizontal } from "@lucide/svelte";
  import AgentDefaultsSettings from "../AgentDefaultsSettings.svelte";
  import AgentLimitSetting from "../AgentLimitSetting.svelte";
  import AgentModelSettings from "../AgentModelSettings.svelte";
  import AgentSettingSourcesSetting from "../AgentSettingSourcesSetting.svelte";
  import { DEFAULT_LIVE_RUNS, MAX_LIVE_RUNS } from "../../workbench/vocabulary";
  import { DEFAULT_TERMINAL_SESSIONS, MAX_TERMINAL_SESSIONS } from "../../terminal/sessionLimit";

  const LIMIT_FIELDS = {
    liveRuns: "max_live_runs",
    terminalSessions: "max_terminal_sessions",
  } as const;

  function openFullHostSettings() {
    window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: "agents" }));
  }

  function openPermissionsSettings() {
    window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: "permissions" }));
  }
</script>

<div class="flex flex-col gap-4 p-4 max-w-5xl" data-testid="agents-configure-defaults">
  <div class="gp-card p-3.5 flex flex-wrap items-center justify-between gap-3">
    <div class="flex items-start gap-2.5 min-w-0">
      <SlidersHorizontal size={15} class="text-accent shrink-0 mt-0.5" aria-hidden="true" />
      <div class="min-w-0">
        <h3 class="text-meta font-medium text-textPrimary">Host-scoped agent defaults</h3>
        <p class="text-micro text-textMuted leading-snug">
          Applies to new agent sessions across every repository on this machine. Stored locally in your Waylode config directory.
        </p>
      </div>
    </div>
    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1.5"
        data-size="sm"
        data-testid="configure-open-full-settings"
        onclick={openFullHostSettings}
      >
        <span>Full host settings</span>
        <ExternalLink size={11} aria-hidden="true" />
      </button>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1.5"
        data-variant="ghost"
        data-size="sm"
        onclick={openPermissionsSettings}
      >
        <span>Repository trust</span>
        <ExternalLink size={11} aria-hidden="true" />
      </button>
    </div>
  </div>

  <div class="grid grid-cols-1 lg:grid-cols-2 gap-4 items-start">
    <section class="gp-card p-4 flex flex-col gap-3">
      <AgentDefaultsSettings active={true} />
    </section>

    <section class="gp-card p-4 flex flex-col gap-4">
      <h3 class="gp-label">Run and session limits</h3>
      <AgentLimitSetting
        field={LIMIT_FIELDS.liveRuns}
        label="Agents running at once"
        testid="configure-agent-live-runs"
        max={MAX_LIVE_RUNS}
        fallback={DEFAULT_LIVE_RUNS}
        active={true}
      >
        Task runs that may be live together across every repository — up to {MAX_LIVE_RUNS} ({DEFAULT_LIVE_RUNS} by default).
      </AgentLimitSetting>
      <AgentLimitSetting
        field={LIMIT_FIELDS.terminalSessions}
        label="Terminal sessions open at once"
        testid="configure-terminal-sessions"
        max={MAX_TERMINAL_SESSIONS}
        fallback={DEFAULT_TERMINAL_SESSIONS}
        active={true}
      >
        Shells, agent tabs, and task terminals open together — up to {MAX_TERMINAL_SESSIONS} ({DEFAULT_TERMINAL_SESSIONS} by default).
      </AgentLimitSetting>
    </section>
  </div>

  <section class="gp-card p-4 flex flex-col gap-3">
    <AgentSettingSourcesSetting active={true} />
  </section>

  <section class="gp-card p-4 flex flex-col gap-3">
    <AgentModelSettings active={true} />
  </section>
</div>
