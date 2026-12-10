<script lang="ts">
  import { RefreshCw, Copy, Check, AlertTriangle } from "@lucide/svelte";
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
  import LazyMount from "../LazyMount.svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import KeybindingsSettings from "../KeybindingsSettings.svelte";
  import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";

  const loadProfilesSection = () => import("./ProfilesSettingsSection.svelte");
  const loadModsSection = () => import("./ModsSettingsSection.svelte");

  let {
    active = false,
    shown,
    onOpenWorkspaceImporter,
  }: {
    active?: boolean;
    shown: (id: string) => boolean;
    onOpenWorkspaceImporter: () => void;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);

  /** Result of the most recent manual check; null until one is pressed or synced. */
  let manualUpdateResult = $state<UpdateCheck | null>(null);
  let updateOpenError = $state<string | null>(null);
  let checkingUpdate = $state(false);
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

  let copiedChecksum = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  $effect(() => {
    // Clearing stale manual status whenever the user switches release channels.
    void activeUpdateChannel;
    manualUpdateResult = null;
    updateOpenError = null;
  });

  $effect(() => {
    // Clear any prior external-open error when a new update result lands.
    void displayedUpdate;
    updateOpenError = null;
  });

  $effect(() => () => {
    if (copyTimer) clearTimeout(copyTimer);
  });

  async function copyChecksumsCommand(text: string) {
    if (!text) return;
    if (await copyText(text)) {
      copiedChecksum = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copiedChecksum = false), 1500);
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
  <div data-setting="profiles-presets" hidden={!shown("profiles-presets")}>
    {#if active}
      <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "presets" }} />
    {/if}
  </div>
  <div data-setting="profiles-portable" hidden={!shown("profiles-portable")}>
    {#if active}
      <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "portable" }} />
    {/if}
  </div>
  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["config-portability"])}>
    <div data-setting="config-portability" hidden={!shown("config-portability")}>
      <KeybindingsSettings mode="portability" />
    </div>
  </section>
  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["workspace-importer"])}>
    <div data-setting="workspace-importer" hidden={!shown("workspace-importer")} class="flex items-center justify-between gap-3 flex-wrap">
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
  </section>
  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["diagnostics-bundle", "crash-reports"])}>
    <h3 class="gp-label">Diagnostics &amp; support</h3>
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
  <div data-setting="mods-manager" hidden={!shown("mods-manager")}>
    {#if active}
      <LazyMount load={loadModsSection} name="Mods manager" />
    {/if}
  </div>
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
        class="gp-btn flex items-center gap-1.5" data-size="sm"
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
              onclick={() => void copyChecksumsCommand(checksumsCommand)}
              class="gp-btn shrink-0 flex items-center gap-1"
              data-size="sm"
              aria-label="Copy SHA-256 verification command"
            >
              {#if copiedChecksum}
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
