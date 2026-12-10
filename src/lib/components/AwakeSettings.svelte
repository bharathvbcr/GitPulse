<script lang="ts">
  import {
    AlertTriangle,
    BatteryCharging,
    Check,
    Clock,
    Copy,
    Cpu,
    Moon,
    Play,
    Plus,
    RefreshCw,
    ShieldAlert,
    ShieldCheck,
    Square,
    Thermometer,
  } from "@lucide/svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import AwakeAdvancedDrawers from "./settings/AwakeAdvancedDrawers.svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { isTauri } from "../platform";
  import { copyText } from "../desktop/clipboard";
  import { askConfirm } from "../stores/modalStore";
  import { formatError } from "../ui/formatError";
  import {
    keepAwakeBackstopLabel,
    keepAwakeRelaunchBrowserMessage,
    keepAwakeUnavailableNotice,
    osDisplayName,
  } from "../ui/platformCopy";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import {
    VENTILATION_SAFETY_NOTICE,
    awakeDismissAudioDevice,
    awakeEnd,
    awakeExtend,
    awakeHotspotSecretDelete,
    awakeHotspotSecretSave,
    awakeRelaunchBrowser,
    awakeRunningApps,
    awakeSettingsGet,
    awakeSettingsSave,
    awakeSetupCommands,
    awakeStart,
    awakeStatus,
    describeEndOutcome,
    describeEndReason,
    describeLidState,
    describeThermal,
    formatRemainingSecs,
    validateAwakeConfig,
  } from "../awake/client";
  import {
    AWAKE_LIMITS,
    defaultAwakeConfig,
    type AwakeConfig,
    type AwakeSnapshot,
    type RunningAppInfo,
    type SudoersSetupInfo,
  } from "../awake/types";

  let {
    shown,
    filtering = false,
    active = false,
    expandedDisclosures = new Set<string>(),
  }: {
    shown: (id: string) => boolean;
    filtering?: boolean;
    active?: boolean;
    expandedDisclosures?: ReadonlySet<string>;
  } = $props();

  const DURATION_OPTIONS = [
    { value: "1800", label: "30m", title: "Keep awake for 30 minutes" },
    { value: "3600", label: "1h", title: "Keep awake for 1 hour" },
    { value: "7200", label: "2h", title: "Keep awake for 2 hours" },
    { value: "14400", label: "4h", title: "Keep awake for 4 hours" },
    { value: "28800", label: "8h", title: "Keep awake for 8 hours" },
  ] as const;

  const AUTO_CAP_OPTIONS = [
    { value: "3600", label: "1h", title: "Stop auto-awake after 1 hour max" },
    { value: "7200", label: "2h", title: "Stop auto-awake after 2 hours max" },
    { value: "14400", label: "4h", title: "Stop auto-awake after 4 hours max" },
    { value: "28800", label: "8h", title: "Stop auto-awake after 8 hours max" },
  ] as const;

  const AUTO_GRACE_OPTIONS = [
    { value: "30", label: "30s", title: "Wait 30 seconds after agents go idle" },
    { value: "120", label: "2m", title: "Wait 2 minutes after agents go idle" },
    { value: "300", label: "5m", title: "Wait 5 minutes after agents go idle" },
    { value: "600", label: "10m", title: "Wait 10 minutes after agents go idle" },
  ] as const;

  const SERIOUS_TIMEOUT_OPTIONS = [
    { value: "300", label: "5m", title: "End lid-closed session after 5 minutes at Serious thermal state" },
    { value: "600", label: "10m", title: "End lid-closed session after 10 minutes at Serious thermal state" },
    { value: "900", label: "15m", title: "End lid-closed session after 15 minutes at Serious thermal state" },
    { value: "1800", label: "30m", title: "End lid-closed session after 30 minutes at Serious thermal state" },
  ] as const;

  const any = (ids: readonly string[]) => ids.some((id) => shown(id));
  const isMac = $derived($hostPlatform.os === "macos");

  let config = $state<AwakeConfig>(defaultAwakeConfig());
  let snapshot = $state<AwakeSnapshot | null>(null);
  let setupInfo = $state<SudoersSetupInfo | null>(null);
  let runningApps = $state<RunningAppInfo[]>([]);

  let busy = $state(false);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  let batteryLpmDraft = $state("40");
  let batteryEndDraft = $state("10");
  let customMinutesDraft = $state("60");
  let hotspotSsidDraft = $state("");
  let hotspotPasswordDraft = $state("");
  let secretBusy = $state(false);
  let secretNotice = $state<string | null>(null);

  let copiedCmd = $state<"install" | "uninstall" | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  function syncDrafts(next: AwakeConfig) {
    config = next;
    batteryLpmDraft = String(next.battery_low_power_floor);
    batteryEndDraft = String(next.battery_end_floor);
    customMinutesDraft = String(Math.round(next.default_duration_secs / 60));
    hotspotSsidDraft = next.hotspot_ssid;
  }

  async function refreshAll() {
    if (!isMac || !isTauri() || loading) return;
    loading = true;
    try {
      const [statusResult, settingsResult, setupResult, appsResult] = await Promise.all([
        awakeStatus(),
        awakeSettingsGet(),
        awakeSetupCommands(),
        awakeRunningApps(),
      ]);
      snapshot = statusResult;
      setupInfo = setupResult;
      runningApps = appsResult;
      syncDrafts(settingsResult);
      error = null;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      loading = false;
    }
  }

  async function refreshStatusAndApps() {
    if (!isMac || !isTauri()) return;
    try {
      const [nextStatus, nextApps] = await Promise.all([awakeStatus(), awakeRunningApps()]);
      snapshot = nextStatus;
      setupInfo = nextStatus.sudoers;
      runningApps = nextApps;
    } catch (cause) {
      error = formatError(cause);
    }
  }

  async function refreshSetupOnly() {
    if (!isMac || !isTauri() || busy) return;
    busy = true;
    error = null;
    try {
      setupInfo = await awakeSetupCommands();
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function saveConfig(next: AwakeConfig) {
    const validation = validateAwakeConfig(next);
    if (validation) {
      error = validation;
      return;
    }
    if (!isTauri()) {
      syncDrafts(next);
      return;
    }
    busy = true;
    error = null;
    try {
      const saved = await awakeSettingsSave(next);
      syncDrafts(saved);
      notice = null;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function savePatch(patch: Partial<AwakeConfig>) {
    await saveConfig({ ...config, ...patch });
  }

  async function startTimed() {
    if (busy || !isTauri()) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeStart({
        durationSecs: config.default_duration_secs,
        autoAgents: false,
        screenAwake: config.keep_screen_awake,
      });
      setupInfo = snapshot.sudoers;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function startAuto() {
    if (busy || !isTauri()) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeStart({
        autoAgents: true,
        screenAwake: config.keep_screen_awake,
      });
      setupInfo = snapshot.sudoers;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function extendSession(addSecs: number) {
    if (busy || !isTauri()) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeExtend(addSecs);
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function endSession() {
    if (busy || !isTauri()) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeEnd();
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function dismissAudioDevice(saveId: number) {
    if (busy || !isTauri()) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeDismissAudioDevice(saveId);
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function relaunchBrowser(pid: number, bundleId: string, name: string) {
    if (busy || !isTauri()) return;
    const confirmed = await askConfirm({
      title: `Relaunch ${name} with unthrottled flags?`,
      message: keepAwakeRelaunchBrowserMessage(name, bundleId, pid),
      confirmLabel: "Relaunch unthrottled",
    });
    if (!confirmed) return;
    busy = true;
    error = null;
    try {
      snapshot = await awakeRelaunchBrowser(pid, bundleId);
      notice = `${name} relaunched with occlusion-throttling disabled.`;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }

  async function copySetupCommand(kind: "install" | "uninstall", text: string) {
    if (!text) return;
    if (await copyText(text)) {
      copiedCmd = kind;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copiedCmd = null;
      }, 1500);
    }
  }

  async function toggleFreezeBundle(bundleId: string, inFreezeList: boolean) {
    const nextFreeze = inFreezeList
      ? config.freeze_list.filter((id) => id !== bundleId)
      : [...new Set([...config.freeze_list, bundleId])];
    await savePatch({ freeze_list: nextFreeze });
    if (isTauri()) {
      runningApps = await awakeRunningApps().catch(() => runningApps);
    }
  }

  async function toggleAgentBundle(bundleId: string) {
    const exists = config.agent_list.includes(bundleId);
    const nextAgents = exists
      ? config.agent_list.filter((id) => id !== bundleId)
      : [...config.agent_list, bundleId];
    await savePatch({ agent_list: nextAgents });
  }

  async function commitCustomDuration() {
    const mins = Number(customMinutesDraft);
    if (!Number.isFinite(mins) || !Number.isInteger(mins)) {
      error = "Enter a whole number of minutes.";
      return;
    }
    await savePatch({ default_duration_secs: mins * 60 });
  }

  async function commitBatteryFloors() {
    const lpm = Number(batteryLpmDraft);
    const end = Number(batteryEndDraft);
    if (!Number.isInteger(lpm) || !Number.isInteger(end)) {
      error = "Battery floors must be whole percentages.";
      return;
    }
    await savePatch({
      battery_low_power_floor: lpm,
      battery_end_floor: end,
    });
  }

  async function commitHotspotSsid() {
    await savePatch({ hotspot_ssid: hotspotSsidDraft.trim() });
  }

  async function saveHotspotPassword() {
    const ssid = hotspotSsidDraft.trim();
    if (!ssid) {
      error = "Enter the iPhone Hotspot SSID before saving a Keychain password.";
      return;
    }
    if (!hotspotPasswordDraft) {
      error = KEEP_AWAKE_COPY.hotspotPasswordMissing;
      return;
    }
    if (!isTauri()) return;
    secretBusy = true;
    error = null;
    secretNotice = null;
    try {
      await awakeHotspotSecretSave(ssid, hotspotPasswordDraft);
      hotspotPasswordDraft = "";
      secretNotice = `Saved Keychain password for “${ssid}”.`;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      secretBusy = false;
    }
  }

  async function deleteHotspotPassword() {
    const ssid = hotspotSsidDraft.trim();
    if (!ssid) {
      error = "Enter the SSID whose Keychain password should be deleted.";
      return;
    }
    if (!isTauri()) return;
    secretBusy = true;
    error = null;
    secretNotice = null;
    try {
      await awakeHotspotSecretDelete(ssid);
      hotspotPasswordDraft = "";
      secretNotice = `Deleted Keychain password for “${ssid}”.`;
    } catch (cause) {
      error = formatError(cause);
    } finally {
      secretBusy = false;
    }
  }

  $effect(() => {
    if (!active || !isMac || !isTauri()) return;
    void refreshAll();
    const stopTimer = createAdaptiveTimer(() => {
      if (snapshot?.active) void refreshStatusAndApps();
    }, 5_000);
    return () => {
      stopTimer();
    };
  });

  $effect(() => () => {
    if (copyTimer) clearTimeout(copyTimer);
  });

  const effectiveSetup = $derived(setupInfo ?? snapshot?.sudoers ?? null);
  const effectiveDurationValue = $derived(
    DURATION_OPTIONS.some((o) => o.value === String(config.default_duration_secs))
      ? String(config.default_duration_secs)
      : "",
  );
  const autoCapValue = $derived(
    AUTO_CAP_OPTIONS.some((o) => o.value === String(config.auto_agents_max_secs))
      ? String(config.auto_agents_max_secs)
      : "14400",
  );
  const autoGraceValue = $derived(
    AUTO_GRACE_OPTIONS.some((o) => o.value === String(config.auto_agents_grace_secs))
      ? String(config.auto_agents_grace_secs)
      : "120",
  );
  const seriousTimeoutValue = $derived(
    SERIOUS_TIMEOUT_OPTIONS.some((o) => o.value === String(config.sustained_serious_lid_closed_secs))
      ? String(config.sustained_serious_lid_closed_secs)
      : "900",
  );
</script>

<div class="flex flex-col gap-4" data-awake-settings>
  {#if !isMac && !filtering}
    <div class="gp-notice" data-tone="info" role="status" data-awake-unsupported>
      <div class="min-w-0 flex-1">
        {keepAwakeUnavailableNotice()}
      </div>
    </div>
  {/if}

  {#if isMac && !filtering}
    <div class="gp-notice" data-tone="warn" role="note" data-testid="awake-ventilation-notice">
      <AlertTriangle size={14} class="shrink-0 mt-0.5" />
      <div class="min-w-0 flex-1">
        <strong>Thermal &amp; ventilation safety:</strong> {VENTILATION_SAFETY_NOTICE}. Lid-closed operation keeps the CPU/GPU active with restricted airflow; Waylode ends the session automatically if battery or thermal safety floors trip.
      </div>
    </div>
  {/if}

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="awake-error">
      <AlertTriangle size={14} class="shrink-0 mt-0.5" />
      <div class="min-w-0 flex-1">{error}</div>
    </div>
  {/if}

  {#if notice}
    <div class="gp-notice" data-tone="info" role="status" data-testid="awake-notice">
      <div class="min-w-0 flex-1">{notice}</div>
    </div>
  {/if}

  <!-- 1. Live Session & Ventilation -->
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-session-control"])}
    data-group="session-control"
  >
    <div class="flex items-center justify-between gap-2">
      <h3 class="gp-label flex items-center gap-1.5"><Moon size={13} /> Session status</h3>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={busy || loading || !isMac}
        onclick={() => void refreshAll()}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        Refresh
      </button>
    </div>

    <div data-setting="awake-session-control" hidden={!shown("awake-session-control")} class="flex flex-col gap-3">
      <div class="rounded-xl border border-edge bg-surfaceHover/40 p-3 flex flex-col gap-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span
              class="gp-chip"
              data-tone={snapshot?.active ? "ok" : "neutral"}
              data-kind="label"
            >
              {snapshot?.active ? "Awake active" : "Inactive"}
            </span>
            {#if snapshot?.active}
              <span class="text-textPrimary text-meta font-semibold tabular-nums">
                {formatRemainingSecs(snapshot.remainingSecs)} remaining
              </span>
              <span class="text-textMuted text-micro">
                {snapshot.mode?.kind === "autoAgents" ? "Auto (agents running)" : "Timed"}
              </span>
            {/if}
          </div>
          <span class="text-micro text-textMuted">
            {snapshot?.tier === "lidClosedPmset"
              ? "Tier: Lid-closed (pmset)"
              : "Tier: Unprivileged assertion (lid open / docked)"}
          </span>
        </div>

        {#if snapshot}
          <div class="grid grid-cols-2 sm:grid-cols-4 gap-2 text-micro text-textMuted">
            <div>{describeLidState(snapshot.lidState)}</div>
            <div class="flex items-center gap-1">
              <BatteryCharging size={11} />
              <span>
                {snapshot.batteryPct !== null ? `${snapshot.batteryPct}%` : "No battery %"}
                {snapshot.batteryCharging ? " (charging)" : ""}
                {snapshot.instantWatts !== null ? ` · ${snapshot.instantWatts.toFixed(1)}W` : ""}
              </span>
            </div>
            <div class="flex items-center gap-1">
              <Thermometer size={11} />
              <span>Thermal: {describeThermal(snapshot.thermalState)}</span>
            </div>
            <div>
              LPM: {snapshot.lowPowerMode === null ? "Unknown" : snapshot.lowPowerMode ? "On" : "Off"}
              {#if snapshot.frozenCount > 0} · {snapshot.frozenCount} frozen{/if}
              {#if snapshot.dockerFrozen} · Docker paused{/if}
            </div>
          </div>

          {#if snapshot.foreignSleepDisabled}
            <div class="gp-notice" data-tone="warn" role="status">
              <ShieldAlert size={13} class="shrink-0 mt-0.5" />
              <div class="min-w-0 flex-1">
                <code>SleepDisabled</code> is already set to <code>1</code> outside Waylode. Waylode will not overwrite foreign sleep configuration.
              </div>
            </div>
          {/if}

          {#if snapshot.lastEndReason}
            <div class="text-micro text-textMuted">
              Last session: {describeEndReason(snapshot.lastEndReason)}
              {#if snapshot.lastEndOutcome} — {describeEndOutcome(snapshot.lastEndOutcome)}{/if}
            </div>
          {/if}

          {#if snapshot.lastError}
            <div class="text-micro text-danger" role="status">{snapshot.lastError}</div>
          {/if}

          {#each snapshot.warnings as warning, idx (`warn-${idx}`)}
            <div class="text-micro text-warn" role="status">{warning}</div>
          {/each}
        {/if}

        <div class="flex flex-wrap items-center gap-2 pt-1">
          {#if snapshot?.active}
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              disabled={busy}
              onclick={() => void extendSession(1800)}
            >
              <Plus size={11} />
              +30m
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-variant="danger"
              data-size="sm"
              disabled={busy}
              onclick={() => void endSession()}
            >
              <Square size={11} />
              End Keep Awake
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-variant="primary"
              data-size="sm"
              disabled={busy || !isMac}
              onclick={() => void startTimed()}
            >
              <Play size={11} />
              Start ({formatRemainingSecs(config.default_duration_secs)})
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              disabled={busy || !isMac}
              onclick={() => void startAuto()}
            >
              <Cpu size={11} />
              Start auto (while agents run)
            </button>
          {/if}
        </div>
        <p class="text-micro text-textMuted">{VENTILATION_SAFETY_NOTICE}.</p>
      </div>
    </div>
  </section>

  <!-- 2. Privileged Lid-Closed Setup -->
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-setup"])}
    data-group="setup"
  >
    <div class="flex items-center justify-between gap-2">
      <h3 class="gp-label flex items-center gap-1.5"><ShieldCheck size={13} /> Privileged lid-closed setup</h3>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={busy || !isMac}
        onclick={() => void refreshSetupOnly()}
      >
        <RefreshCw size={11} />
        Check setup
      </button>
    </div>

    <div data-setting="awake-setup" hidden={!shown("awake-setup")} class="flex flex-col gap-2.5">
      <p class="text-micro text-textMuted">
        {osDisplayName("macos")} requires root <code>pmset</code> privileges to stay awake with the lid closed when no external display is connected. Waylode never runs an interactive privilege prompt and never stores an admin password — instead you can install a narrow 4-command sudoers rule at <code>{effectiveSetup?.sudoersPath ?? "/etc/sudoers.d/waylode-awake"}</code>.
      </p>

      <div class="flex flex-wrap items-center gap-2 text-micro">
        <span
          class="gp-chip"
          data-tone={effectiveSetup?.installed ? "ok" : "warn"}
          data-kind="label"
        >
          {effectiveSetup?.installed ? "Sudoers rule installed" : "Sudoers rule not installed"}
        </span>
        <span
          class="gp-chip"
          data-tone={effectiveSetup?.backstopInstalled && effectiveSetup?.backstopCurrent ? "ok" : "neutral"}
          data-kind="label"
        >
          {keepAwakeBackstopLabel(effectiveSetup?.backstopInstalled ?? false, effectiveSetup?.backstopCurrent ?? false)}
        </span>
        {#if snapshot?.backstopArmed}
          <span class="gp-chip" data-tone="info" data-kind="label">Backstop armed</span>
        {/if}
      </div>

      {#if effectiveSetup?.probeError}
        <p class="text-micro text-warn" role="status">{effectiveSetup.probeError}</p>
      {/if}

      {#if effectiveSetup?.foreignSleepDisabled}
        <p class="text-micro text-warn" role="status">
          <code>SleepDisabled</code> is currently enabled externally; restore normal system sleep before removing the rule.
        </p>
      {/if}

      {#if effectiveSetup?.installCommand}
        <div class="flex flex-col gap-1">
          <div class="flex items-center justify-between gap-2">
            <span class="text-meta font-medium text-textPrimary">Install command (run in Terminal)</span>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              onclick={() => void copySetupCommand("install", effectiveSetup.installCommand)}
            >
              {#if copiedCmd === "install"}<Check size={11} />{:else}<Copy size={11} />{/if}
              {copiedCmd === "install" ? "Copied" : "Copy install"}
            </button>
          </div>
          <pre class="rounded-lg border border-edge bg-surfaceHover/40 p-2 font-mono text-micro text-textPrimary overflow-x-auto select-text">{effectiveSetup.installCommand}</pre>
        </div>
      {/if}

      {#if effectiveSetup?.uninstallBlockedReason}
        <div class="gp-notice" data-tone="warn" role="status">
          <AlertTriangle size={13} class="shrink-0 mt-0.5" />
          <div class="min-w-0 flex-1">{effectiveSetup.uninstallBlockedReason}</div>
        </div>
      {/if}

      {#if effectiveSetup?.uninstallCommand}
        <div class="flex flex-col gap-1">
          <div class="flex items-center justify-between gap-2">
            <span class="text-meta font-medium text-textPrimary">Safe uninstall command</span>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-size="sm"
              disabled={Boolean(effectiveSetup.uninstallBlockedReason)}
              onclick={() => void copySetupCommand("uninstall", effectiveSetup.uninstallCommand)}
            >
              {#if copiedCmd === "uninstall"}<Check size={11} />{:else}<Copy size={11} />{/if}
              {copiedCmd === "uninstall" ? "Copied" : "Copy uninstall"}
            </button>
          </div>
          <pre class="rounded-lg border border-edge bg-surfaceHover/40 p-2 font-mono text-micro text-textPrimary overflow-x-auto select-text">{effectiveSetup.uninstallCommand}</pre>
        </div>
      {/if}
    </div>
  </section>

  <!-- 3. Session & Screen -->
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-default-duration", "awake-auto-agents", "awake-keep-screen", "awake-tray-countdown"])}
    data-group="session-screen"
  >
    <h3 class="gp-label flex items-center gap-1.5"><Clock size={13} /> Session &amp; Screen</h3>

    <div data-setting="awake-default-duration" hidden={!shown("awake-default-duration")} class="flex flex-col gap-2">
      <div class="text-meta font-medium text-textPrimary">Default duration</div>
      <SettingSegment
        ariaLabel="Default Keep Awake duration"
        options={DURATION_OPTIONS}
        value={effectiveDurationValue}
        disabled={busy}
        onselect={(v) => void savePatch({ default_duration_secs: Number(v) })}
      />
      <div class="flex items-center gap-2">
        <label class="text-micro text-textMuted" for="awake-custom-duration-mins">Custom (minutes, 1–1440)</label>
        <input
          id="awake-custom-duration-mins"
          type="number"
          min={1}
          max={1440}
          class="gp-field w-24"
          bind:value={customMinutesDraft}
          disabled={busy}
          onchange={() => void commitCustomDuration()}
        />
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy}
          onclick={() => void commitCustomDuration()}
        >
          Apply
        </button>
      </div>
    </div>

    <div data-setting="awake-auto-agents" hidden={!shown("awake-auto-agents")} class="flex flex-col gap-2">
      <SettingToggle
        label="Auto-keep-awake while agents run"
        description="Automatically start and maintain a Keep Awake session whenever managed runs or agent terminals are active."
        ariaLabel="Auto-keep-awake while agents run"
        checked={config.auto_agents_enabled}
        disabled={busy}
        onchange={(next) => void savePatch({ auto_agents_enabled: next })}
      />
      <div class="pl-4 flex flex-col gap-2">
        <div>
          <div class="text-micro text-textMuted mb-1">Maximum auto-awake cap</div>
          <SettingSegment
            ariaLabel="Auto-awake max cap"
            size="sm"
            options={AUTO_CAP_OPTIONS}
            value={autoCapValue}
            disabled={busy}
            onselect={(v) => void savePatch({ auto_agents_max_secs: Number(v) })}
          />
        </div>
        <div>
          <div class="text-micro text-textMuted mb-1">Idle grace before ending</div>
          <SettingSegment
            ariaLabel="Auto-awake idle grace"
            size="sm"
            options={AUTO_GRACE_OPTIONS}
            value={autoGraceValue}
            disabled={busy}
            onselect={(v) => void savePatch({ auto_agents_grace_secs: Number(v) })}
          />
        </div>
      </div>
    </div>

    <div data-setting="awake-keep-screen" hidden={!shown("awake-keep-screen")}>
      <SettingToggle
        label="Keep screen on & unlocked"
        description="Holds an IOKit PreventUserIdleDisplaySleep assertion while the lid is open so the display does not dim or auto-lock."
        ariaLabel="Keep screen on and unlocked"
        checked={config.keep_screen_awake}
        disabled={busy}
        onchange={(next) => void savePatch({ keep_screen_awake: next })}
      />
    </div>

    <div data-setting="awake-tray-countdown" hidden={!shown("awake-tray-countdown")}>
      <SettingToggle
        label="Show countdown in menu bar"
        description="Displays the remaining Keep Awake time beside the Waylode menu bar icon."
        ariaLabel="Show Keep Awake countdown in menu bar"
        checked={config.show_countdown_in_tray}
        disabled={busy}
        onchange={(next) => void savePatch({ show_countdown_in_tray: next })}
      />
    </div>
  </section>

  <!-- 4. Battery & Thermal Safety Floors -->
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-battery-floors", "awake-thermal-rules"])}
    data-group="safety-floors"
  >
    <h3 class="gp-label flex items-center gap-1.5"><BatteryCharging size={13} /> Battery &amp; Thermal Safety Floors</h3>

    <div data-setting="awake-battery-floors" hidden={!shown("awake-battery-floors")} class="flex flex-col gap-2">
      <div class="text-meta font-medium text-textPrimary">Battery thresholds (on battery power)</div>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          <span>Enable Low Power Mode at (%)</span>
          <input
            type="number"
            min={AWAKE_LIMITS.minBatteryLowPowerFloor}
            max={AWAKE_LIMITS.maxBatteryLowPowerFloor}
            class="gp-field w-28"
            aria-label="Battery Low Power Mode floor percentage"
            bind:value={batteryLpmDraft}
            disabled={busy}
            onchange={() => void commitBatteryFloors()}
          />
        </label>
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          <span>End session &amp; sleep at (%)</span>
          <input
            type="number"
            min={AWAKE_LIMITS.minBatteryEndFloor}
            max={AWAKE_LIMITS.maxBatteryEndFloor}
            class="gp-field w-28"
            aria-label="Battery end floor percentage"
            bind:value={batteryEndDraft}
            disabled={busy}
            onchange={() => void commitBatteryFloors()}
          />
        </label>
      </div>
      <p class="text-micro text-textMuted">
        If battery telemetry becomes unreadable for two consecutive checks while active, Keep Awake fails closed and restores system sleep.
      </p>
    </div>

    <div data-setting="awake-thermal-rules" hidden={!shown("awake-thermal-rules")} class="flex flex-col gap-2">
      <SettingToggle
        label="Thermal safety rules"
        description="Enables Low Power Mode at Serious thermal state and ends the session immediately at Critical thermal state."
        ariaLabel="Enable thermal safety rules"
        checked={config.thermal_rules}
        disabled={busy}
        onchange={(next) => void savePatch({ thermal_rules: next })}
      />
      <SettingToggle
        label="Hold Low Power Mode until Nominal"
        description="Keeps thermal Low Power Mode active until thermal state cools back to Nominal instead of flapping at Fair."
        ariaLabel="Hold Low Power Mode until thermal state returns to Nominal"
        checked={config.thermal_hold_until_nominal}
        disabled={busy || !config.thermal_rules}
        onchange={(next) => void savePatch({ thermal_hold_until_nominal: next })}
      />
      <div class="flex flex-col gap-1">
        <div class="text-meta font-medium text-textPrimary">Sustained Serious lid-closed timeout</div>
        <SettingSegment
          ariaLabel="Sustained Serious lid-closed timeout"
          size="sm"
          options={SERIOUS_TIMEOUT_OPTIONS}
          value={seriousTimeoutValue}
          disabled={busy || !config.thermal_rules}
          onselect={(v) => void savePatch({ sustained_serious_lid_closed_secs: Number(v) })}
        />
        <p class="text-micro text-textMuted">
          Ends the session and sleeps if the Mac remains in Serious thermal state with the lid closed past this limit.
        </p>
      </div>
    </div>
  </section>

  <!-- 5. Advanced Progressive-Disclosure Drawers -->
  <AwakeAdvancedDrawers
    {shown}
    {expandedDisclosures}
    {config}
    {snapshot}
    {runningApps}
    {busy}
    {isMac}
    {secretBusy}
    {secretNotice}
    bind:hotspotSsidDraft
    bind:hotspotPasswordDraft
    onSavePatch={savePatch}
    onDismissAudioDevice={dismissAudioDevice}
    onRefreshStatusAndApps={refreshStatusAndApps}
    onToggleFreezeBundle={toggleFreezeBundle}
    onToggleAgentBundle={toggleAgentBundle}
    onRelaunchBrowser={relaunchBrowser}
    onCommitHotspotSsid={commitHotspotSsid}
    onSaveHotspotPassword={saveHotspotPassword}
    onDeleteHotspotPassword={deleteHotspotPassword}
  />
</div>
