<script lang="ts">
  import {
    AlertTriangle,
    Globe,
    Lock,
    RefreshCw,
    Trash2,
    VolumeX,
    Wifi,
  } from "@lucide/svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import Checkbox from "../Checkbox.svelte";
  import SettingsDisclosure from "./SettingsDisclosure.svelte";
  import {
    KEEP_AWAKE_COPY,
    keepAwakeBrightnessRestoreRefused,
    osDisplayName,
  } from "../../ui/platformCopy";
  import type {
    AwakeConfig,
    AwakeSnapshot,
    RunningAppInfo,
  } from "../../awake/types";

  let {
    shown,
    expandedDisclosures = new Set<string>(),
    config,
    snapshot,
    runningApps,
    busy,
    isMac,
    secretBusy,
    secretNotice,
    hotspotSsidDraft = $bindable(""),
    hotspotPasswordDraft = $bindable(""),
    onSavePatch,
    onDismissAudioDevice,
    onRefreshStatusAndApps,
    onToggleFreezeBundle,
    onToggleAgentBundle,
    onRelaunchBrowser,
    onCommitHotspotSsid,
    onSaveHotspotPassword,
    onDeleteHotspotPassword,
  }: {
    shown: (id: string) => boolean;
    expandedDisclosures?: ReadonlySet<string>;
    config: AwakeConfig;
    snapshot: AwakeSnapshot | null;
    runningApps: readonly RunningAppInfo[];
    busy: boolean;
    isMac: boolean;
    secretBusy: boolean;
    secretNotice: string | null;
    hotspotSsidDraft?: string;
    hotspotPasswordDraft?: string;
    onSavePatch: (patch: Partial<AwakeConfig>) => Promise<void>;
    onDismissAudioDevice: (saveId: string) => Promise<void>;
    onRefreshStatusAndApps: () => Promise<void>;
    onToggleFreezeBundle: (bundleId: string, currentlyInList: boolean) => Promise<void>;
    onToggleAgentBundle: (bundleId: string) => Promise<void>;
    onRelaunchBrowser: (pid: number, bundleId: string, name: string) => Promise<void>;
    onCommitHotspotSsid: () => Promise<void>;
    onSaveHotspotPassword: () => Promise<void>;
    onDeleteHotspotPassword: () => Promise<void>;
  } = $props();

  const LID_RULE_IDS = [
    "awake-darken-display",
    "awake-lock-screen",
    "awake-mute-audio",
    "awake-low-power",
    "awake-freeze-apps",
    "awake-docker-rule",
    "awake-app-nap",
  ] as const;

  const NETWORK_RULE_IDS = [
    "awake-browser-throttling",
    "awake-hotspot",
  ] as const;

  const any = (ids: readonly string[]) => ids.some((id) => shown(id));
  const lidVisibleCount = $derived(LID_RULE_IDS.filter((id) => shown(id)).length);
  const networkVisibleCount = $derived(NETWORK_RULE_IDS.filter((id) => shown(id)).length);
</script>

<!-- Advanced Drawer 1: When Lid Closes (7 rules) -->
<SettingsDisclosure
  id="awake-lid-rules"
  title="Advanced · When lid closes"
  count={lidVisibleCount}
  forceOpen={expandedDisclosures.has("awake-lid-rules")}
  hidden={!any(LID_RULE_IDS)}
  testid="awake-lid-rules-disclosure"
>
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(LID_RULE_IDS)}
    data-group="lid-closes"
  >
    <h3 class="gp-label">When lid closes</h3>

    <div data-setting="awake-darken-display" hidden={!shown("awake-darken-display")} class="flex flex-col gap-1.5">
      <SettingToggle
        label="Darken display & keyboard backlight"
        description="Saves current display and keyboard brightness and dims them to 0 while the lid is closed, restoring on lid open."
        ariaLabel="Darken display and keyboard backlight on lid close"
        checked={config.darken_display_on_lid_close}
        disabled={busy}
        onchange={(next) => void onSavePatch({ darken_display_on_lid_close: next })}
      />
      {#if snapshot?.displayRestoreRefused || snapshot?.keyboardRestoreRefused}
        <div class="gp-notice" data-tone="warn" role="status">
          <AlertTriangle size={13} class="shrink-0 mt-0.5" />
          <div class="min-w-0 flex-1">
            {keepAwakeBrightnessRestoreRefused(snapshot.displayRestoreRefused, snapshot.keyboardRestoreRefused)}
          </div>
        </div>
      {/if}
    </div>

    <div data-setting="awake-lock-screen" hidden={!shown("awake-lock-screen")}>
      <SettingToggle
        label="Lock screen on lid close"
        description={KEEP_AWAKE_COPY.lockScreenDescription}
        ariaLabel="Lock screen on lid close"
        checked={config.lock_screen_on_lid_close}
        disabled={busy}
        onchange={(next) => void onSavePatch({ lock_screen_on_lid_close: next })}
      />
    </div>

    <div data-setting="awake-mute-audio" hidden={!shown("awake-mute-audio")} class="flex flex-col gap-2">
      <SettingToggle
        label="Mute audio on lid close"
        description="Mutes active CoreAudio outputs when the lid closes and restores each device's volume and mute state when the lid opens or the device reconnects."
        ariaLabel="Mute audio on lid close"
        checked={config.mute_on_lid_close}
        disabled={busy}
        onchange={(next) => void onSavePatch({ mute_on_lid_close: next })}
      />
      {#if snapshot && snapshot.waitingAudioDevices.length > 0}
        <div class="rounded-lg border border-edge bg-surfaceHover/40 p-2.5 flex flex-col gap-1.5" data-testid="awake-waiting-audio">
          <div class="flex items-center gap-1.5 text-meta font-medium text-textPrimary">
            <VolumeX size={12} />
            <span>Disconnected audio devices waiting to restore</span>
          </div>
          {#each snapshot.waitingAudioDevices as dev (dev.saveId)}
            <div class="flex items-center justify-between gap-2 text-micro">
              <span class="min-w-0 truncate text-textMuted">{dev.name} (<code class="font-mono">{dev.deviceUid}</code>)</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={busy}
                onclick={() => void onDismissAudioDevice(dev.saveId)}
              >
                Stop Waiting
              </button>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <div data-setting="awake-low-power" hidden={!shown("awake-low-power")}>
      <SettingToggle
        label="Low Power Mode on lid close"
        description={KEEP_AWAKE_COPY.lowPowerDescription}
        ariaLabel="Enable Low Power Mode on lid close"
        checked={config.low_power_on_lid_close}
        disabled={busy}
        onchange={(next) => void onSavePatch({ low_power_on_lid_close: next })}
      />
    </div>

    <div data-setting="awake-freeze-apps" hidden={!shown("awake-freeze-apps")} class="flex flex-col gap-2">
      <div class="flex items-center justify-between gap-2">
        <div>
          <div class="text-meta font-medium text-textPrimary">Freeze background apps on lid close</div>
          <div class="text-micro text-textMuted">
            Sends <code>SIGSTOP</code> while the lid is closed and <code>SIGCONT</code> on open/end. System apps, Waylode, terminals, browsers, and active agents are always protected.
          </div>
        </div>
        <button
          type="button"
          class="gp-btn shrink-0 inline-flex items-center gap-1"
          data-size="sm"
          disabled={busy || !isMac}
          onclick={() => void onRefreshStatusAndApps()}
        >
          <RefreshCw size={11} />
          Refresh apps
        </button>
      </div>

      <SettingToggle
        label="Freeze all other apps"
        description="Also freeze non-protected background desktop apps not in the never-freeze agent list."
        ariaLabel="Freeze all other non-protected apps on lid close"
        checked={config.freeze_all_apps}
        disabled={busy}
        onchange={(next) => void onSavePatch({ freeze_all_apps: next })}
      />

      {#if runningApps.length > 0}
        <div class="max-h-44 overflow-y-auto rounded-lg border border-edge bg-surfaceHover/40 p-2 flex flex-col gap-1" data-testid="awake-running-apps">
          {#each runningApps as app (app.pid)}
            {@const isAgentProtected = config.agent_list.includes(app.bundleId)}
            <div class="flex items-center justify-between gap-2 py-0.5 text-micro">
              <Checkbox
                label={`${app.name} (${app.bundleId})`}
                ariaLabel={`Freeze ${app.name} on lid close`}
                checked={app.inFreezeList}
                disabled={busy || app.protected || isAgentProtected}
                onchange={() => void onToggleFreezeBundle(app.bundleId, app.inFreezeList)}
              />
              <div class="flex items-center gap-1.5 shrink-0">
                {#if app.protected}
                  <span class="gp-chip" data-tone="neutral" data-size="inline">Protected</span>
                {:else}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => void onToggleAgentBundle(app.bundleId)}
                  >
                    {isAgentProtected ? "In agent list" : "Protect as agent"}
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {:else}
        <p class="text-micro text-textMuted">
          Freeze list: {config.freeze_list.length === 0 ? "none" : config.freeze_list.join(", ")}.
        </p>
      {/if}
    </div>

    <div data-setting="awake-docker-rule" hidden={!shown("awake-docker-rule")}>
      <SettingToggle
        label="Docker idle rule"
        description="Freeze Docker Desktop when no containers are running while the lid is closed."
        ariaLabel="Freeze Docker Desktop when idle on lid close"
        checked={config.docker_rule}
        disabled={busy}
        onchange={(next) => void onSavePatch({ docker_rule: next })}
      />
    </div>

    <div data-setting="awake-app-nap" hidden={!shown("awake-app-nap")}>
      <SettingToggle
        label="Disable App Nap for agent apps"
        description="Temporarily sets NSAppSleepDisabled for your configured agent apps during an active Keep Awake session and restores prior defaults on end."
        ariaLabel="Disable App Nap for agent apps"
        checked={config.disable_app_nap_for_agents}
        disabled={busy}
        onchange={(next) => void onSavePatch({ disable_app_nap_for_agents: next })}
      />
    </div>
  </section>
</SettingsDisclosure>

<!-- Advanced Drawer 2: Browser Occlusion Throttling & iPhone Hotspot Failover -->
<SettingsDisclosure
  id="awake-network-rules"
  title="Advanced · Browser throttling & iPhone Hotspot"
  count={networkVisibleCount}
  forceOpen={expandedDisclosures.has("awake-network-rules")}
  hidden={!any(NETWORK_RULE_IDS)}
  testid="awake-network-rules-disclosure"
>
  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-browser-throttling"])}
    data-group="browser-throttling"
  >
    <h3 class="gp-label flex items-center gap-1.5"><Globe size={13} /> Browser Occlusion Throttling</h3>
    <div data-setting="awake-browser-throttling" hidden={!shown("awake-browser-throttling")} class="flex flex-col gap-2">
      <p class="text-micro text-textMuted">
        Detects Chromium-based browsers (Chrome, Arc, Brave, Edge, Vivaldi, Comet) launched without <code>--disable-backgrounding-occluded-windows</code> and <code>--disable-renderer-backgrounding</code>, which {osDisplayName("macos")} throttles when the lid is closed.
      </p>
      {#if snapshot && snapshot.throttledBrowsers.length > 0}
        <div class="flex flex-col gap-2" data-testid="awake-throttled-browsers">
          {#each snapshot.throttledBrowsers as browser (`${browser.pid}-${browser.bundleId}`)}
            <div class="rounded-lg border border-edge bg-surfaceHover/40 p-2.5 flex items-center justify-between gap-2">
              <div class="min-w-0">
                <div class="text-meta font-medium text-textPrimary">{browser.name} (PID {browser.pid})</div>
                <div class="text-micro text-textMuted font-mono truncate">Missing: {browser.flags.join(" ")}</div>
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={busy}
                onclick={() => void onRelaunchBrowser(browser.pid, browser.bundleId, browser.name)}
              >
                Relaunch unthrottled
              </button>
            </div>
          {/each}
        </div>
      {:else}
        <p class="text-micro text-textMuted">All running Chromium browsers have occlusion throttling disabled.</p>
      {/if}
    </div>
  </section>

  <section
    class="gp-card p-4 flex flex-col gap-3"
    hidden={!any(["awake-hotspot"])}
    data-group="hotspot"
  >
    <h3 class="gp-label flex items-center gap-1.5"><Wifi size={13} /> iPhone Hotspot Failover</h3>
    <div data-setting="awake-hotspot" hidden={!shown("awake-hotspot")} class="flex flex-col gap-2.5">
      <SettingToggle
        label="Enable iPhone Hotspot failover"
        description="Switches Wi-Fi to your WPA2/WPA3 iPhone Hotspot when primary connectivity drops during a Keep Awake session."
        ariaLabel="Enable iPhone Hotspot failover"
        checked={config.hotspot_enabled}
        disabled={busy}
        onchange={(next) => void onSavePatch({ hotspot_enabled: next })}
      />

      <div class="flex flex-col gap-2">
        <label class="flex items-center gap-2 text-meta">
          <span class="w-28 shrink-0 text-textPrimary font-medium">Hotspot SSID</span>
          <input
            type="text"
            class="gp-field min-w-0 flex-1"
            placeholder="e.g. Bharath’s iPhone"
            maxlength={64}
            spellcheck="false"
            autocomplete="off"
            aria-label="iPhone Hotspot SSID"
            bind:value={hotspotSsidDraft}
            disabled={busy}
            onchange={() => void onCommitHotspotSsid()}
          />
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            disabled={busy}
            onclick={() => void onCommitHotspotSsid()}
          >
            Save SSID
          </button>
        </label>

        <label class="flex items-center gap-2 text-meta">
          <span class="w-28 shrink-0 text-textPrimary font-medium">Keychain password</span>
          <input
            type="password"
            class="gp-field min-w-0 flex-1"
            placeholder={KEEP_AWAKE_COPY.hotspotPasswordPlaceholder}
            autocomplete="new-password"
            aria-label="iPhone Hotspot Keychain password"
            bind:value={hotspotPasswordDraft}
            disabled={busy || secretBusy}
          />
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            disabled={busy || secretBusy || !hotspotPasswordDraft || !hotspotSsidDraft.trim()}
            onclick={() => void onSaveHotspotPassword()}
          >
            <Lock size={11} />
            Save
          </button>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="ghost"
            data-size="sm"
            disabled={busy || secretBusy || !hotspotSsidDraft.trim()}
            onclick={() => void onDeleteHotspotPassword()}
            aria-label="Delete Keychain password"
          >
            <Trash2 size={11} />
            Delete
          </button>
        </label>
      </div>

      {#if secretNotice}
        <p class="text-micro text-ok" role="status">{secretNotice}</p>
      {/if}
      {#if snapshot?.hotspotActive}
        <p class="text-micro text-ok" role="status">Hotspot failover active.</p>
      {/if}
      {#if snapshot?.hotspotLastError}
        <p class="text-micro text-warn" role="status">{snapshot.hotspotLastError}</p>
      {/if}

      <p class="text-micro text-textMuted">
        {KEEP_AWAKE_COPY.hotspotPrivacyNote}
      </p>
    </div>
  </section>
</SettingsDisclosure>
