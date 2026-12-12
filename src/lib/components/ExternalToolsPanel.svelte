<script lang="ts">
  /**
   * Probe + install UI for `devmap` and `manvi`.
   *
   * Used from Settings → Agents (where the Manvi policy card points at it) and
   * Code → Map (when missing). One owner so the surfaces cannot disagree about which
   * path answered or what command runs.
   */
  import { onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { Download, RefreshCw, X } from "@lucide/svelte";
  import { formatError } from "../ui/formatError";
  import {
    cancelExternalToolInstall,
    getExternalToolsStatus,
    installButtonLabel,
    installExternalTool,
    setExternalToolDisabled,
    toolStatusSummary,
    type ExternalTool,
    type InstallOutcome,
    type ToolInstallProgress,
    type ToolStatus,
    type ToolsStatus,
  } from "../tools/externalTools";
  import { openSetupWizard } from "../tools/onboardingStore";
  import { confirmAndUninstall } from "../tools/confirmUninstall";
  import BrandMark from "./BrandMark.svelte";
  import InstallProgressBar from "./onboarding/InstallProgressBar.svelte";

  let {
    /** When set, only this tool's row is shown (Map → devmap, MANVI → manvi). */
    only = null,
    compact = false,
    onInstalled,
  }: {
    only?: ExternalTool | null;
    compact?: boolean;
    onInstalled?: (tool: ExternalTool) => void;
  } = $props();

  let status = $state<ToolsStatus | null>(null);
  let loadError = $state<string | null>(null);
  let installing = $state<ExternalTool | null>(null);
  let lastOutcome = $state<InstallOutcome | null>(null);
  let progress = $state<ToolInstallProgress | null>(null);
  let active = true;
  let unlistenProgress: (() => void) | null = null;

  function stopProgressListener() {
    const fn = unlistenProgress;
    unlistenProgress = null;
    if (!fn) return;
    try {
      fn();
    } catch {
      // Mocked or torn-down WebView environments may omit `__TAURI_EVENT_PLUGIN_INTERNALS__`.
    }
  }

  const rows = $derived.by((): ToolStatus[] => {
    if (!status) return [];
    if (only === "devmap") return [status.devmap];
    if (only === "manvi") return [status.manvi];
    return [status.devmap, status.manvi];
  });

  async function refresh() {
    try {
      status = await getExternalToolsStatus();
      loadError = null;
    } catch (error) {
      status = null;
      loadError = formatError(error);
    }
  }

  async function runInstall(tool: ExternalTool) {
    if (installing) return;
    installing = tool;
    lastOutcome = null;
    progress = null;
    stopProgressListener();
    try {
      const fn = await listen<ToolInstallProgress>("tool-install-progress", (event) => {
        if (active && event.payload.tool === tool) progress = event.payload;
      });
      if (active) {
        unlistenProgress = fn;
      } else {
        try {
          fn();
        } catch {
          // Ignore teardown errors if unmounted before registration resolved.
        }
      }
    } catch {
      // Progress streaming is a courtesy; installation still proceeds without it.
    }
    try {
      const outcome = await installExternalTool(tool);
      lastOutcome = outcome;
      await refresh();
      if (outcome.ok) onInstalled?.(tool);
    } catch (error) {
      lastOutcome = {
        tool,
        ok: false,
        binary: null,
        lookup: null,
        version: null,
        source_used: null,
        command: "",
        exit_code: null,
        stdout: "",
        stderr: formatError(error),
        timed_out: false,
        cancelled: false,
        reason: formatError(error),
      };
    } finally {
      stopProgressListener();
      installing = null;
      progress = null;
    }
  }

  async function cancel() {
    await cancelExternalToolInstall();
  }

  async function toggleDisabled(tool: ExternalTool, disabled: boolean) {
    try {
      await setExternalToolDisabled(tool, disabled);
      await refresh();
    } catch (error) {
      loadError = formatError(error);
    }
  }

  async function uninstall(tool: ExternalTool) {
    try {
      if (await confirmAndUninstall(tool)) await refresh();
    } catch (error) {
      loadError = formatError(error);
    }
  }

  onMount(() => {
    active = true;
    void refresh();
    return () => {
      active = false;
      stopProgressListener();
    };
  });
</script>

<div class="space-y-2">
  {#if loadError}
    <p class="text-warn text-micro">{loadError}</p>
  {:else if !status}
    <p class="text-textMuted text-micro">Checking installed tools…</p>
  {:else}
    {#each rows as row, i (`${row.tool}#${i}`)}
      <div
        class="rounded-xl border border-edge bg-background/60 {compact
          ? 'p-2'
          : 'p-2.5'} space-y-1.5"
      >
        <div class="flex items-start gap-2">
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-1.5 text-textPrimary text-meta font-medium font-mono">
              {#if row.tool === "manvi"}
                <BrandMark mark="manvi" size={14} class="shrink-0" />
              {/if}
              <span>{row.tool}</span>
            </div>
            <div class="text-textMuted text-micro font-mono break-all leading-snug">
              {toolStatusSummary(row)}
            </div>
            {#if !row.installed && row.source_checkout}
              <div class="text-textMuted text-micro mt-0.5 break-all">
                Source: {row.source_checkout}
              </div>
            {/if}
            {#if !row.install_ready && row.install_block}
              <div class="text-warn text-micro mt-0.5">
                {row.install_block}
              </div>
            {/if}
          </div>
          <div class="flex shrink-0 items-center gap-1">
            <button
              type="button"
              class="gp-btn px-2! text-micro" data-size="sm"
              onclick={() => openSetupWizard(row.tool, "explain")}
            >
              Setup
            </button>
            {#if installing === row.tool}
              <button
                type="button"
                class="gp-btn px-2! text-micro inline-flex items-center gap-1" data-size="sm"
                onclick={() => void cancel()}
              >
                <X size={10} />
                Cancel
              </button>
            {:else}
              <button
                type="button"
                class="gp-btn px-2! text-micro" data-size="sm"
                onclick={() => void toggleDisabled(row.tool, !row.disabled)}
              >
                {row.disabled ? "Enable" : "Disable"}
              </button>
              <button
                type="button"
                class="gp-btn px-2! text-micro" data-size="sm"
                onclick={() => void uninstall(row.tool)}
              >
                Uninstall
              </button>
              <button
                type="button"
                class="gp-btn px-2! text-micro inline-flex items-center gap-1" data-size="sm"
                disabled={!row.install_ready || installing !== null || row.disabled === true}
                title={row.install_command}
                onclick={() => void runInstall(row.tool)}
              >
                {#if row.installed}
                  <RefreshCw size={10} />
                {:else}
                  <Download size={10} />
                {/if}
                {installButtonLabel(row)}
              </button>
            {/if}
          </div>
        </div>
        {#if !compact}
          <p class="text-textMuted text-micro font-mono break-all leading-snug opacity-80">
            {row.install_command}
          </p>
        {/if}
      </div>
    {/each}
  {/if}

  {#if lastOutcome && (!only || lastOutcome.tool === only)}
    <div
      class="rounded-lg border px-2 py-1.5 text-micro leading-snug space-y-1.5 {lastOutcome.ok
        ? 'border-ok/35 text-ok'
        : 'border-danger/35 text-danger'}"
    >
      {#if lastOutcome.ok}
        Installed {lastOutcome.tool} at {lastOutcome.binary}
      {:else if lastOutcome.cancelled}
        Install canceled.
      {:else}
        <p>{lastOutcome.reason ?? (lastOutcome.stderr || "Install failed")}</p>
        <button
          type="button"
          class="gp-btn px-2! text-micro inline-flex items-center gap-1"
          data-size="sm"
          disabled={installing !== null}
          onclick={() => lastOutcome && void runInstall(lastOutcome.tool)}
        >
          <RefreshCw size={10} />
          Try download again
        </button>
      {/if}
    </div>
  {/if}

  {#if installing}
    <InstallProgressBar
      tool={installing}
      {progress}
      onCancel={() => void cancel()}
      compact={compact}
    />
  {/if}
</div>
