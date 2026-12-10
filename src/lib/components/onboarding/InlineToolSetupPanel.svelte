<script lang="ts">
  /**
   * Reusable inline tool-setup panel for optional `devmap` (DevCouncil) and
   * `manvi` CLIs. Mounted contextually inside the Code (Map) and Agents views
   * when a binary is missing, powered by `onboardingStore`.
   */
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    Check,
    ChevronDown,
    ChevronRight,
    Download,
    RefreshCw,
    ShieldCheck,
    Wrench,
    X,
  } from "@lucide/svelte";
  import {
    cancelInstall,
    ensureToolsStatus,
    onboardingStore,
    refreshSuiteStatus,
    retryWizardLoad,
    runInstall,
    runInstallStack,
    runVerify,
    setupOutcome,
  } from "../../tools/onboardingStore";
  import { bestInstallRung, toolStatusSummary, type ExternalTool } from "../../tools/externalTools";
  import { PREREQ_REMEDIATION } from "../../tools/devcouncilInstall";
  import { hostPlatform } from "../../stores/platformStore";
  import { bundleInstallTip } from "../../ui/platformCopy";
  import BrandMark from "../BrandMark.svelte";

  let {
    tool,
    title,
    description,
    showStackOption = false,
    onInstalled,
  }: {
    tool: ExternalTool;
    title?: string;
    description?: string;
    showStackOption?: boolean;
    onInstalled?: () => void;
  } = $props();

  const status = onboardingStore.status;
  const suite = onboardingStore.suite;
  const stackInstall = onboardingStore.stackInstall;
  const ladder = onboardingStore.ladder;
  const preflight = onboardingStore.preflight;
  const installing = onboardingStore.installing;
  const progressLine = onboardingStore.progressLine;
  const lastOutcome = onboardingStore.lastOutcome;
  const verify = onboardingStore.verify;
  const verifying = onboardingStore.verifying;
  const loadError = onboardingStore.loadError;
  const actionError = onboardingStore.actionError;

  let prereqsOpen = $state(false);
  let loadedTool = $state<ExternalTool | null>(null);

  const toolStatus = $derived($status ? (tool === "devmap" ? $status.devmap : $status.manvi) : null);
  const installed = $derived(Boolean(toolStatus?.installed));
  const installReady = $derived(toolStatus?.install_ready ?? true);
  const outcome = $derived(setupOutcome($verify, tool));
  const platformTip = $derived(bundleInstallTip($hostPlatform.os));

  const heading = $derived(
    title ?? (tool === "devmap" ? "Install DevMap for Code Map" : "Install Manvi for Agent Policy & Harness"),
  );
  const copy = $derived(
    description ??
      (tool === "devmap"
        ? "DevMap builds the local code graph, symbol search, and blast radius. Core Git works without it."
        : "Manvi adds deterministic command gates, policy checks, and managed agent runs. Core Git works without it."),
  );

  const missingPrereqs = $derived(
    ($preflight?.checks ?? []).filter((check) => !check.present),
  );

  onMount(() => {
    void ensureToolsStatus();
    void refreshSuiteStatus();
  });

  $effect(() => {
    if (prereqsOpen && loadedTool !== tool) {
      loadedTool = tool;
      retryWizardLoad(tool);
    }
  });

  async function installOne() {
    const preferred = bestInstallRung($ladder);
    const preset = tool === "devmap" ? "analysis" : undefined;
    const result = await runInstall(tool, preferred, preset);
    if (result?.ok) {
      onInstalled?.();
    }
  }

  async function installFullStack() {
    const ok = await runInstallStack({ devcouncilPreset: "analysis" });
    if (ok) {
      onInstalled?.();
    }
  }

  function togglePrereqs() {
    prereqsOpen = !prereqsOpen;
    if (prereqsOpen) {
      loadedTool = tool;
      retryWizardLoad(tool);
    }
  }
</script>

<section
  class="rounded-2xl border border-edge bg-surface/85 p-4 space-y-3 text-left"
  data-testid="inline-tool-setup"
  data-tool={tool}
  aria-label={heading}
>
  <div class="flex flex-wrap items-start justify-between gap-2">
    <div class="flex items-start gap-2.5 min-w-0">
      <div class="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-xl border border-accent/35 bg-accent/10 text-accent">
        {#if tool === "manvi"}
          <BrandMark mark="manvi" size={16} />
        {:else}
          <Wrench size={15} />
        {/if}
      </div>
      <div class="min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <h3 class="text-xs font-semibold text-textPrimary">{heading}</h3>
          <span
            class="gp-chip text-micro"
            data-tone={installed ? "ok" : "warn"}
            data-kind="label"
          >
            {#if !$status}
              Checking…
            {:else if installed}
              Ready
            {:else}
              Not installed
            {/if}
          </span>
        </div>
        <p class="mt-0.5 text-meta text-textMuted leading-relaxed">{copy}</p>
        {#if toolStatus}
          <p class="mt-1 font-mono text-micro text-textMuted break-all">
            {toolStatusSummary(toolStatus)}
          </p>
        {/if}
      </div>
    </div>
  </div>

  {#if $installing !== null}
    <div class="rounded-xl border border-accent/35 bg-accent/8 p-3 space-y-1.5" role="status" data-testid="inline-setup-progress">
      <div class="flex items-center justify-between gap-2">
        <span class="inline-flex items-center gap-1.5 text-meta font-medium text-textPrimary">
          <RefreshCw size={12} class="animate-spin text-accent" />
          {$stackInstall.currentLabel ?? `Installing ${$installing}…`}
        </span>
        <button
          type="button"
          class="gp-btn text-micro inline-flex items-center gap-1"
          data-size="sm"
          onclick={() => void cancelInstall()}
        >
          <X size={11} />
          Cancel
        </button>
      </div>
      {#if $progressLine}
        <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
      {/if}
    </div>
  {:else}
    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1.5"
        disabled={$installing !== null || !installReady}
        onclick={() => void installOne()}
        data-testid="inline-setup-install"
      >
        <Download size={12} />
        {installed ? `Reinstall ${tool}` : `Install ${tool}`}
      </button>

      {#if showStackOption && (!$status?.devmap?.installed || !$status?.manvi?.installed)}
        <button
          type="button"
          class="gp-btn text-meta inline-flex items-center gap-1.5"
          disabled={$installing !== null}
          onclick={() => void installFullStack()}
          data-testid="inline-setup-install-stack"
        >
          <Download size={12} />
          Install DevCouncil &amp; Manvi
        </button>
      {/if}

      <button
        type="button"
        class="gp-btn text-meta inline-flex items-center gap-1"
        aria-expanded={prereqsOpen}
        onclick={togglePrereqs}
        data-testid="inline-setup-prereqs-toggle"
      >
        {#if prereqsOpen}<ChevronDown size={12} />{:else}<ChevronRight size={12} />{/if}
        Check prerequisites
      </button>

      <button
        type="button"
        class="gp-btn text-meta inline-flex items-center gap-1"
        disabled={$verifying}
        onclick={() => void runVerify(tool)}
        data-testid="inline-setup-verify"
      >
        <ShieldCheck size={12} class={$verifying ? "animate-pulse" : ""} />
        {$verifying ? "Verifying…" : "Verify"}
      </button>
    </div>

    {#if toolStatus && !installReady && toolStatus.install_block}
      <p class="text-micro text-warn" role="status">{toolStatus.install_block}</p>
    {/if}
  {/if}

  {#if $loadError}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="setup-read-error">
      <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <div class="min-w-0 flex-1 space-y-1.5">
        <p class="text-meta">Couldn't read the install options. {$loadError}</p>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => retryWizardLoad(tool)}>
          Try again
        </button>
      </div>
    </div>
  {/if}

  {#if $actionError}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="inline-setup-action-error">
      <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <p class="text-meta">{$actionError}</p>
    </div>
  {/if}

  {#if $lastOutcome && $lastOutcome.tool === tool && !$lastOutcome.ok}
    <div class="gp-notice" data-tone="warn" role="status" data-testid="inline-setup-outcome">
      <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <p class="text-meta">
        {$lastOutcome.cancelled
          ? "Install canceled."
          : ($lastOutcome.reason ?? ($lastOutcome.stderr || `Couldn't install ${tool}.`))}
      </p>
    </div>
  {/if}

  {#if $stackInstall.failed}
    <div class="gp-notice" data-tone="warn" role="status">
      <p class="text-micro">{$stackInstall.failed.reason}</p>
    </div>
  {/if}

  {#if outcome === "passed"}
    <div class="gp-notice" data-tone="ok" role="status" data-testid="inline-setup-verified">
      <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <div class="min-w-0 flex-1">
        <p class="text-meta font-medium">Setup verified — {tool} is ready.</p>
        {#if $verify?.binary}
          <p class="font-mono text-micro text-textMuted break-all">{$verify.binary}</p>
        {/if}
      </div>
    </div>
  {:else if outcome === "failed"}
    <div class="gp-notice" data-tone="warn" role="status" data-testid="inline-setup-verify-failed">
      <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <div class="min-w-0 flex-1 space-y-1">
        <p class="text-meta font-medium">Setup is not complete — verify did not pass.</p>
        {#each ($verify?.checks ?? []).filter((c) => !c.ok) as failed (failed.name)}
          <p class="text-micro text-textMuted">{failed.name}: {failed.detail}</p>
        {/each}
      </div>
    </div>
  {/if}

  {#if prereqsOpen}
    <div class="rounded-xl border border-edge bg-background/50 p-3 space-y-2" data-testid="inline-setup-prereqs">
      <div class="flex items-center justify-between gap-2">
        <span class="gp-label">Prerequisites</span>
        <button type="button" class="gp-btn text-micro" data-size="sm" onclick={() => retryWizardLoad(tool)}>
          Rescan
        </button>
      </div>
      {#if !$preflight}
        <p class="text-micro text-textMuted">Checking prerequisites…</p>
      {:else}
        <ul class="space-y-1">
          {#each $preflight.checks as check (check.name)}
            <li class="flex items-start justify-between gap-2 text-micro">
              <span class="font-mono text-textPrimary">{check.name}</span>
              <span class={check.present ? "text-ok" : "text-warn"}>
                {check.present ? (check.version ?? "Ready") : "Missing"}
              </span>
            </li>
          {/each}
        </ul>
        {#if missingPrereqs.length > 0}
          <div class="pt-1.5 space-y-1">
            {#each missingPrereqs as miss (miss.name)}
              {@const hint = PREREQ_REMEDIATION[miss.name]}
              {#if hint}
                <p class="text-micro text-textMuted">
                  <span class="font-medium text-textPrimary">{miss.name}:</span> {hint.summary}
                </p>
              {/if}
            {/each}
          </div>
        {/if}
      {/if}
      {#if $suite && tool === "devmap"}
        <p class="text-micro text-textMuted pt-1">
          DevCouncil suite: {$suite.suite.components.filter((c) => c.installed).length}/{$suite.suite.components.length} installed.
        </p>
      {/if}
      {#if platformTip}
        <p class="text-micro text-textMuted pt-1">{platformTip}</p>
      {/if}
    </div>
  {/if}
</section>
