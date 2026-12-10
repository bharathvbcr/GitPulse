<script lang="ts">
  import { AlertTriangle, Check, Copy, RefreshCw } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { copyText } from "../../desktop/clipboard";
  import { openExternal } from "../../desktop/openExternal";
  import { formatError } from "../../ui/formatError";
  import { APP_VERSION } from "../../diagnostics/diagnostics";
  import {
    checkForAppUpdate,
    describeInstallGuidance,
    describeUpdateCheck,
    formatChecksumsCommand,
    isBetaVersion,
    isDismissed,
    lastUpdateCheck,
    updateCheckInFlight,
    type UpdateCheck,
    type UpdateStatus,
  } from "../../updates/updateCheck";
  import type { SettingsSubTabId } from "../../ui/settingsSections";
  import SettingToggle from "../SettingToggle.svelte";
  import HostLoadSetting from "../HostLoadSetting.svelte";
  import IdleMemorySetting from "../IdleMemorySetting.svelte";
  import HostLoadInputSetting from "../HostLoadInputSetting.svelte";
  import HostLoadDiskGuardSetting from "../HostLoadDiskGuardSetting.svelte";
  import WatchScopeSetting from "../WatchScopeSetting.svelte";
  import AwakeSettings from "../AwakeSettings.svelte";
  import PermissionsSettings from "../PermissionsSettings.svelte";
  import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";
  import SettingsDisclosure from "./SettingsDisclosure.svelte";

  let {
    active = false,
    activeSubTab = "diagnostics",
    shown,
    filtering = false,
    expandedDisclosures = new Set<string>(),
    onOpenWorkspaceImporter,
  }: {
    active?: boolean;
    activeSubTab?: SettingsSubTabId;
    shown: (id: string) => boolean;
    filtering?: boolean;
    expandedDisclosures?: ReadonlySet<string>;
    onOpenWorkspaceImporter?: () => void;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);

  // The catalog ids of the host-load input rows, one per governor input.
  const HOST_LOAD_INPUT_ROWS = [
    "host-load-swap",
    "host-load-compressor",
    "host-load-cpu",
    "host-load-thermal",
    "host-load-battery",
    "host-load-disk",
    "host-load-disk-fill",
    "host-load-disk-coverage",
  ] as const;
  const HOST_LOAD_ADVANCED_ROWS = [...HOST_LOAD_INPUT_ROWS, "watch-scope"] as const;
  // The host-load input id behind the compressor row: a stored threshold key, not copy.
  const COMPRESSOR_INPUT = "compressor_segments" as const;

  let manualUpdateResult = $state<UpdateCheck | null>(null);
  let updateOpenError = $state<string | null>(null);
  let checkingUpdate = $state(false);
  let copiedKey = $state("");
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  let updateBusy = $derived(checkingUpdate || $updateCheckInFlight);
  let activeUpdateChannel = $derived($interfaceStore.includeBetaUpdates ? "beta" : "stable");
  let displayedUpdate = $derived.by(() => {
    const candidate = manualUpdateResult ?? $lastUpdateCheck;
    if (!candidate) return null;
    if (candidate.channel && candidate.channel !== activeUpdateChannel) return null;
    return candidate;
  });
  let updateStatus = $derived<UpdateStatus | null>(
    displayedUpdate ? describeUpdateCheck(displayedUpdate) : null,
  );
  let updateUrl = $derived(displayedUpdate?.releaseUrl ?? "");
  let installGuidance = $derived(
    displayedUpdate ? describeInstallGuidance(displayedUpdate) : null,
  );
  let checksumsCommand = $derived(
    displayedUpdate ? formatChecksumsCommand(displayedUpdate, $hostPlatform.os) : null,
  );
  let updateAlreadySkipped = $derived(
    displayedUpdate
      ? isDismissed(displayedUpdate, $interfaceStore.dismissedUpdateVersion)
      : false,
  );
  let installedBuildChannel = $derived(isBetaVersion(APP_VERSION) ? "beta" : "stable");
  let lastCheckedLabel = $derived(
    $interfaceStore.lastUpdateCheckAt > 0
      ? new Date($interfaceStore.lastUpdateCheckAt).toLocaleString()
      : "Never",
  );

  $effect(() => {
    void activeUpdateChannel;
    manualUpdateResult = null;
    updateOpenError = null;
  });

  $effect(() => {
    void displayedUpdate;
    updateOpenError = null;
  });

  $effect(() => () => {
    if (copyTimer) clearTimeout(copyTimer);
  });

  async function copyCommand(key: string, text: string) {
    if (!text) return;
    if (await copyText(text)) {
      copiedKey = key;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copiedKey = ""), 1500);
    }
  }

  async function runManualUpdateCheck() {
    if (updateBusy) return;
    const expectedChannel = activeUpdateChannel;
    checkingUpdate = true;
    manualUpdateResult = null;
    updateOpenError = null;
    try {
      const result = await checkForAppUpdate({ manual: true });
      if (activeUpdateChannel !== expectedChannel) return;
      manualUpdateResult = result;
      if (result.checked) {
        interfaceStore.markUpdateChecked(Date.now());
      }
    } finally {
      checkingUpdate = false;
    }
  }

  async function openExternalUrl(url: string) {
    if (!url) return;
    updateOpenError = null;
    try {
      await openExternal(url);
    } catch (error) {
      updateOpenError = formatError(error);
    }
  }

  function skipAvailableUpdate() {
    if (!displayedUpdate?.checked || !displayedUpdate.updateAvailable) return;
    interfaceStore.dismissUpdateVersion(displayedUpdate.latestVersion);
  }
</script>

<div class="flex flex-col gap-4">
  <div data-settings-subpanel="diagnostics" hidden={activeSubTab !== "diagnostics"} class="flex flex-col gap-4">
    <section
      class="gp-card p-4 flex flex-col gap-3"
      hidden={!any(["workspace-importer", "diagnostics-bundle", "crash-reports"])}
    >
      <div
        data-setting="workspace-importer"
        hidden={!shown("workspace-importer")}
        class="flex items-center justify-between gap-3 flex-wrap"
      >
        <div>
          <h4 class="gp-label">Workspace &amp; MCP Importer</h4>
          <p class="text-micro text-textMuted">
            Preview and import repositories and MCP servers from Cursor, VS Code, GitKraken, Claude Code, or Codex.
          </p>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={onOpenWorkspaceImporter}
          data-testid="open-workspace-importer-btn"
        >
          Import from Cursor / VS Code / GitKraken…
        </button>
      </div>
      <div data-setting="diagnostics-bundle" hidden={!shown("diagnostics-bundle")}>
        <DiagnosticsBundleCard />
      </div>
      <div data-setting="crash-reports" hidden={!shown("crash-reports")}>
        <SettingToggle
          label="Offer to report crashes"
          description="On by default. After a crash, the next launch shows what Waylode recorded, for you to edit. Nothing is sent unless you press a send button."
          ariaLabel="Offer to report crashes after Waylode quits unexpectedly"
          checked={$interfaceStore.offerCrashReports}
          onchange={(next) => interfaceStore.setOfferCrashReports(next)}
        />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="resources" hidden={activeSubTab !== "resources"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["host-load"])}>
      <div data-setting="host-load" hidden={!shown("host-load")}>
        <HostLoadSetting active={active && activeSubTab === "resources"} />
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["idle-memory"])}>
      <div data-setting="idle-memory" hidden={!shown("idle-memory")}>
        <IdleMemorySetting active={active && activeSubTab === "resources"} />
      </div>
    </section>

    <SettingsDisclosure
      id="host-load-advanced"
      title="Advanced · Host load thresholds & watch scope"
      count={HOST_LOAD_ADVANCED_ROWS.length}
      forceOpen={expandedDisclosures.has("host-load-advanced")}
      hidden={!any(HOST_LOAD_ADVANCED_ROWS)}
      testid="disclosure-host-load-advanced"
    >
      <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(HOST_LOAD_INPUT_ROWS)}>
        <h3 class="gp-label">Host load inputs</h3>
        <div data-setting="host-load-swap" hidden={!shown("host-load-swap")}>
          <HostLoadInputSetting input="swap" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-compressor" hidden={!shown("host-load-compressor")}>
          <HostLoadInputSetting input={COMPRESSOR_INPUT} active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-cpu" hidden={!shown("host-load-cpu")}>
          <HostLoadInputSetting input="load" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-thermal" hidden={!shown("host-load-thermal")}>
          <HostLoadInputSetting input="thermal" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-battery" hidden={!shown("host-load-battery")}>
          <HostLoadInputSetting input="battery" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-disk" hidden={!shown("host-load-disk")}>
          <HostLoadInputSetting input="disk" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-disk-fill" hidden={!shown("host-load-disk-fill")}>
          <HostLoadDiskGuardSetting guard="fill" active={active && activeSubTab === "resources"} />
        </div>
        <div data-setting="host-load-disk-coverage" hidden={!shown("host-load-disk-coverage")}>
          <HostLoadDiskGuardSetting guard="coverage" active={active && activeSubTab === "resources"} />
        </div>
      </section>

      <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["watch-scope"])}>
        <div data-setting="watch-scope" hidden={!shown("watch-scope")}>
          <WatchScopeSetting />
        </div>
      </section>
    </SettingsDisclosure>
  </div>

  <div data-settings-subpanel="awake" hidden={activeSubTab !== "awake"} class="flex flex-col gap-4">
    <AwakeSettings
      {shown}
      {filtering}
      active={active && activeSubTab === "awake"}
      {expandedDisclosures}
    />
  </div>

  <div data-settings-subpanel="permissions" hidden={activeSubTab !== "permissions"} class="flex flex-col gap-4">
    <PermissionsSettings
      active={active && activeSubTab === "permissions"}
      {shown}
      {filtering}
    />
  </div>

  <div data-settings-subpanel="updates" hidden={activeSubTab !== "updates"} class="flex flex-col gap-4">
    <section
      class="gp-card p-4 flex flex-col gap-2"
      hidden={!any(["update-check", "update-betas", "update-now"])}
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h3 class="gp-label">Releases</h3>
        <div class="flex items-center gap-2 text-micro text-textMuted">
          <span class="font-mono text-textPrimary" data-installed-version>v{APP_VERSION}</span>
          <span class="px-1.5 py-0.5 rounded bg-surfaceHover capitalize">{installedBuildChannel}</span>
          <span>Last checked: {lastCheckedLabel}</span>
        </div>
      </div>
      <div data-setting="update-check" hidden={!shown("update-check")}>
        <SettingToggle
          label="Check for new releases"
          description="Off by default. When on, Waylode contacts its own public repository at most once a day to compare release tags. It never downloads or installs anything."
          ariaLabel="Automatically check for new Waylode releases"
          checked={$interfaceStore.checkForUpdates}
          onchange={(next) => interfaceStore.setCheckForUpdates(next)}
        />
      </div>

      <div data-setting="update-betas" hidden={!shown("update-betas")}>
        <SettingToggle
          label="Include beta releases"
          description="Off by default. When on, a check also tells you about betas, which come before each stable release and get less testing. Applies to automatic checks and Check now."
          ariaLabel="Include beta releases in update checks"
          checked={$interfaceStore.includeBetaUpdates}
          onchange={(next) => interfaceStore.setIncludeBetaUpdates(next)}
        />
      </div>

      <div
        data-setting="update-now"
        hidden={!shown("update-now")}
        class="py-1.5 flex items-center justify-between gap-3"
      >
        <span class="text-textPrimary text-meta font-medium">Check now</span>
        <button
          type="button"
          onclick={runManualUpdateCheck}
          disabled={updateBusy}
          class="gp-btn flex items-center gap-1.5"
          data-size="sm"
        >
          <RefreshCw size={11} class={updateBusy ? "animate-spin" : ""} />
          {updateBusy ? "Checking…" : "Check"}
        </button>
      </div>

      {#if updateStatus}
        <div
          class="text-micro {updateStatus.kind === 'available'
            ? 'text-accent'
            : updateStatus.kind === 'failed'
              ? 'text-danger'
              : 'text-textMuted'}"
          role="status"
        >
          {updateStatus.message}
          {#if updateStatus.kind === "available" && updateUrl}
            <button
              type="button"
              onclick={() => openExternalUrl(updateUrl)}
              class="underline underline-offset-2 hover:text-textPrimary ml-1"
            >
              View release
            </button>
            {#if !updateAlreadySkipped}
              <button
                type="button"
                onclick={skipAvailableUpdate}
                class="underline underline-offset-2 text-textMuted hover:text-textPrimary ml-2"
              >
                Skip this version
              </button>
            {:else}
              <span class="ml-2 text-textMuted">(Skipped)</span>
            {/if}
          {:else if updateStatus.kind === "failed" && updateUrl}
            <button
              type="button"
              onclick={() => openExternalUrl(updateUrl)}
              class="underline underline-offset-2 hover:text-textPrimary ml-1"
            >
              Open releases page
            </button>
          {/if}
        </div>
      {/if}

      {#if updateOpenError}
        <div class="text-micro text-danger" role="alert">
          {updateOpenError}
        </div>
      {/if}

      {#if installGuidance && displayedUpdate}
        <div class="mt-1 rounded-lg border border-edge bg-background/60 p-3 flex flex-col gap-2 text-micro">
          <div class="flex items-center justify-between gap-2">
            <span class="font-medium text-textPrimary">{installGuidance.title}</span>
            {#if displayedUpdate.checksumsUrl}
              <button
                type="button"
                onclick={() => openExternalUrl(displayedUpdate.checksumsUrl ?? "")}
                class="underline underline-offset-2 text-textMuted hover:text-textPrimary"
              >
                SHA256SUMS.txt
              </button>
            {/if}
          </div>
          <p class="text-textMuted leading-relaxed">{installGuidance.steps}</p>
          {#if checksumsCommand}
            <div class="flex items-center justify-between gap-2 rounded border border-edge bg-surface px-2 py-1.5 font-mono text-meta text-textPrimary">
              <code class="truncate">{checksumsCommand}</code>
              <button
                type="button"
                onclick={() => copyCommand("update-checksum", checksumsCommand)}
                class="gp-btn shrink-0 flex items-center gap-1"
                data-size="sm"
                aria-label="Copy SHA-256 verification command"
              >
                {#if copiedKey === "update-checksum"}
                  <Check size={11} />
                  Copied
                {:else}
                  <Copy size={11} />
                  Copy
                {/if}
              </button>
            </div>
          {/if}
          {#if installGuidance.warning}
            <p class="flex items-start gap-1.5 text-warn leading-relaxed">
              <AlertTriangle size={12} class="shrink-0 mt-0.5" />
              <span>{installGuidance.warning}</span>
            </p>
          {/if}
        </div>
      {/if}
    </section>
  </div>
</div>
