<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Probe + install UI for `devmap` and `manvi`.
   *
   * Used from Settings → Agents (where the Manvi policy card points at it) and
   * Code → Map (when missing). One owner so the surfaces cannot disagree about which
   * path answered or what command runs.
   */
  import { onMount } from "svelte";
  import Download from "@lucide/svelte/icons/download";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import X from "@lucide/svelte/icons/x";
  import { formatError } from "../ui/formatError";
  import {
    cancelExternalToolInstall,
    getExternalToolsStatus,
    installButtonLabel,
    installExternalTool,
    prebuiltNote,
    setExternalToolDisabled,
    toolStatusSummary,
    type ExternalTool,
    type InstallOutcome,
    type ToolStatus,
  } from "../tools/externalTools";
  import { openSetupWizard } from "../tools/onboardingStore";
  import { confirmAndUninstall } from "../tools/confirmUninstall";
  import {
    applyActionFailure,
    initialExternalToolsPanelState,
    runExternalToolsRefresh,
    type ExternalToolsPanelState,
  } from "../tools/externalToolsPanel";
  import BrandMark from "./BrandMark.svelte";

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

  let panel = $state<ExternalToolsPanelState>(initialExternalToolsPanelState());
  let installing = $state<ExternalTool | null>(null);
  let lastOutcome = $state<InstallOutcome | null>(null);

  const status = $derived(panel.status);
  const loadError = $derived(panel.loadError);
  const actionError = $derived(panel.actionError);
  const loading = $derived(panel.loading);

  const rows = $derived.by((): ToolStatus[] => {
    if (!status) return [];
    if (only === "devmap") return [status.devmap];
    if (only === "manvi") return [status.manvi];
    return [status.devmap, status.manvi];
  });

  async function refresh() {
    await runExternalToolsRefresh(
      () => panel,
      (next) => {
        panel = next;
      },
      getExternalToolsStatus,
      formatError,
    );
  }

  async function runInstall(tool: ExternalTool) {
    if (installing) return;
    installing = tool;
    lastOutcome = null;
    panel = { ...panel, actionError: null };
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
      installing = null;
    }
  }

  async function cancel() {
    await cancelExternalToolInstall();
  }

  async function toggleDisabled(tool: ExternalTool, disabled: boolean) {
    panel = { ...panel, actionError: null };
    try {
      await setExternalToolDisabled(tool, disabled);
      await refresh();
    } catch (error) {
      panel = applyActionFailure(panel, formatError(error));
    }
  }

  async function uninstall(tool: ExternalTool) {
    panel = { ...panel, actionError: null };
    try {
      if (await confirmAndUninstall(tool)) await refresh();
    } catch (error) {
      panel = applyActionFailure(panel, formatError(error));
    }
  }

  onMount(() => {
    void refresh();
  });
</script>

<div class="space-y-2">
  {#if loadError}
    <div class="space-y-1.5">
      <p role="alert" class="text-warn text-micro">{loadError}</p>
      <button
        type="button"
        class="gp-btn px-2! text-micro" data-size="sm"
        disabled={loading}
        onclick={() => void refresh()}
      >
        Try again
      </button>
    </div>
  {:else if !status}
    <p class="text-textMuted text-micro">Checking installed tools…</p>
  {:else}
    {#if actionError}
      <div
        role="alert"
        class="flex items-start justify-between gap-2 rounded-lg border border-danger/35 px-2 py-1.5 text-micro text-danger leading-snug"
      >
        <span class="min-w-0 flex-1 break-words">{actionError}</span>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          aria-label="Dismiss error"
          onclick={() => (panel = { ...panel, actionError: null })}
        >
          <X size={12} />
        </button>
      </div>
    {/if}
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
            {:else if !compact && prebuiltNote(row)}
              <div class="text-textMuted text-micro mt-0.5">
                Ready-made download: {prebuiltNote(row)}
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
              {#if row.installed}
                <button
                  type="button"
                  class="gp-btn px-2! text-micro" data-size="sm"
                  onclick={() => void uninstall(row.tool)}
                >
                  Uninstall
                </button>
              {/if}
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
      class="rounded-lg border px-2 py-1.5 text-micro leading-snug {lastOutcome.ok
        ? 'border-ok/35 text-ok'
        : 'border-danger/35 text-danger'}"
    >
      {#if lastOutcome.ok}
        Installed {lastOutcome.tool} at {lastOutcome.binary}
      {:else if lastOutcome.cancelled}
        Install canceled.
      {:else}
        {lastOutcome.reason ?? (lastOutcome.stderr || "Install failed")}
      {/if}
    </div>
  {/if}

  {#if installing}
    <p class="text-textMuted text-micro flex items-center gap-1.5">
      <RefreshCw size={10} class="animate-spin" />
      Installing {installing}… this can take several minutes.
    </p>
  {/if}
</div>
