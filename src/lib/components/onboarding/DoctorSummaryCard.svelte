<script lang="ts">
  /**
   * Read-only environment health summary for companion binaries, suite
   * components, and saved tool configuration warnings.
   *
   * Runs only read-only status checks (`refreshToolsStatus`,
   * `refreshSuiteStatus`, `refreshToolConfig`) and provides a copyable
   * `waylode doctor --fix` command for external terminals rather than
   * executing unverified remediation from the webview.
   */
  import { AlertTriangle, Check, Clipboard, RefreshCw, Wrench } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import { missingNeeded, versionText } from "../../tools/devcouncilSuite";
  import {
    onboardingStore,
    openSetupWizard,
    refreshSuiteStatus,
    refreshToolConfig,
    refreshToolsStatus,
    setWizardPreset,
  } from "../../tools/onboardingStore";

  export const DOCTOR_FIX_COMMAND = "waylode doctor --fix";

  let {
    compact = false,
  }: {
    compact?: boolean;
  } = $props();

  const status = onboardingStore.status;
  const suite = onboardingStore.suite;
  const config = onboardingStore.config;
  const loadError = onboardingStore.loadError;

  let rescanning = $state(false);
  let copyNote = $state<string | null>(null);

  const missingSuiteComponents = $derived(
    $suite ? missingNeeded($suite.suite.components) : [],
  );

  const missingPrimary = $derived.by(() => {
    const items: Array<{ id: "devmap" | "manvi"; label: string }> = [];
    if ($status && !$status.devmap.installed) {
      items.push({ id: "devmap", label: "devmap (DevCouncil)" });
    }
    if ($status && !$status.manvi.installed) {
      items.push({ id: "manvi", label: "manvi (Manvi)" });
    }
    return items;
  });

  const staleConfigWarnings = $derived($config?.stale ?? []);
  const suiteWarnings = $derived($suite?.warnings ?? []);

  const hasIssues = $derived(
    missingPrimary.length > 0 ||
      missingSuiteComponents.length > 0 ||
      staleConfigWarnings.length > 0 ||
      suiteWarnings.length > 0,
  );

  async function rescan() {
    if (rescanning) return;
    rescanning = true;
    try {
      await Promise.all([
        refreshToolsStatus(),
        refreshSuiteStatus(null),
        refreshToolConfig(),
      ]);
    } finally {
      rescanning = false;
    }
  }

  async function copyDoctorCommand() {
    const copied = await copyText(DOCTOR_FIX_COMMAND);
    copyNote = copied
      ? "Copied — run in a terminal."
      : "Couldn't copy. Copy the command manually.";
  }

  function openMissingSetup(tool: "devmap" | "manvi") {
    openSetupWizard(tool, "install");
    if (tool === "devmap") {
      setWizardPreset("analysis");
    }
  }
</script>

<div
  class="rounded-xl bg-background/60 {compact ? 'p-3 space-y-2.5' : 'p-4 space-y-3'} text-left"
  data-testid="doctor-summary-card"
>
  <div class="flex items-center justify-between gap-2">
    <div class="flex items-center gap-1.5 min-w-0">
      <span class="text-meta font-semibold text-textPrimary">Environment health</span>
      {#if $status}
        <span
          class="gp-chip text-micro"
          data-tone={hasIssues ? "warn" : "ok"}
          data-kind="label"
        >
          {hasIssues ? "Needs attention" : "Healthy"}
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn shrink-0 inline-flex items-center gap-1"
      data-size="sm"
      disabled={rescanning}
      onclick={() => void rescan()}
      data-testid="doctor-rescan"
    >
      <RefreshCw size={10} class={rescanning ? "animate-spin" : undefined} />
      {rescanning ? "Scanning…" : "Rescan"}
    </button>
  </div>

  {#if $loadError}
    <div class="gp-notice text-micro" data-tone="warn" role="status">
      <AlertTriangle size={12} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <span>{$loadError}</span>
    </div>
  {/if}

  {#if $status}
    <div class="space-y-1.5">
      <div class="flex items-center justify-between gap-2 rounded-lg bg-surfaceHover/35 px-2.5 py-1.5">
        <div class="flex items-center gap-2 min-w-0">
          {#if $status.devmap.installed}
            <Check size={12} class="text-ok shrink-0" />
          {:else}
            <AlertTriangle size={12} class="text-warn shrink-0" />
          {/if}
          <span class="font-medium text-micro text-textPrimary truncate">DevMap</span>
          {#if $status.devmap.version}
            <span class="font-mono text-micro text-textMuted truncate">{$status.devmap.version}</span>
          {/if}
        </div>
        {#if !$status.devmap.installed}
          <button
            type="button"
            class="gp-btn shrink-0 inline-flex items-center gap-1"
            data-size="sm"
            onclick={() => openMissingSetup("devmap")}
          >
            <Wrench size={10} />
            Install
          </button>
        {:else}
          <span class="text-micro text-ok shrink-0">Ready</span>
        {/if}
      </div>

      <div class="flex items-center justify-between gap-2 rounded-lg bg-surfaceHover/35 px-2.5 py-1.5">
        <div class="flex items-center gap-2 min-w-0">
          {#if $status.manvi.installed}
            <Check size={12} class="text-ok shrink-0" />
          {:else}
            <AlertTriangle size={12} class="text-warn shrink-0" />
          {/if}
          <span class="font-medium text-micro text-textPrimary truncate">Manvi</span>
          {#if $status.manvi.version}
            <span class="font-mono text-micro text-textMuted truncate">{$status.manvi.version}</span>
          {/if}
        </div>
        {#if !$status.manvi.installed}
          <button
            type="button"
            class="gp-btn shrink-0 inline-flex items-center gap-1"
            data-size="sm"
            onclick={() => openMissingSetup("manvi")}
          >
            <Wrench size={10} />
            Install
          </button>
        {:else}
          <span class="text-micro text-ok shrink-0">Ready</span>
        {/if}
      </div>
    </div>
  {:else}
    <p class="text-micro text-textMuted">Checking companion binaries…</p>
  {/if}

  {#if $suite && missingSuiteComponents.length > 0}
    <div class="rounded-lg bg-surfaceHover/35 px-2.5 py-2 space-y-1.5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-micro font-medium text-warn">
          Missing Analysis suite binaries ({missingSuiteComponents.map((c) => c.id).join(", ")})
        </span>
        <button
          type="button"
          class="gp-btn shrink-0 inline-flex items-center gap-1"
          data-size="sm"
          onclick={() => openMissingSetup("devmap")}
        >
          <Wrench size={10} />
          Set up
        </button>
      </div>
    </div>
  {:else if $suite && $suite.suite.components.length > 0 && !compact}
    <ul class="space-y-1">
      {#each $suite.suite.components as component (component.id)}
        <li class="flex items-center justify-between gap-2 text-micro text-textMuted">
          <span class="font-mono text-textPrimary">{component.id}</span>
          <span class="font-mono truncate">
            {component.installed ? versionText(component.version) : "Not installed"}
          </span>
        </li>
      {/each}
    </ul>
  {/if}

  {#if staleConfigWarnings.length > 0}
    <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="doctor-stale-warnings">
      <AlertTriangle size={12} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <div class="min-w-0 space-y-0.5">
        {#each staleConfigWarnings as warning (`${warning.field}:${warning.path}`)}
          <p>{warning.detail}</p>
        {/each}
      </div>
    </div>
  {/if}

  {#if suiteWarnings.length > 0}
    <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="doctor-suite-warnings">
      <AlertTriangle size={12} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <div class="min-w-0 space-y-0.5">
        {#each suiteWarnings as warning (warning)}
          <p>{warning}</p>
        {/each}
      </div>
    </div>
  {/if}

  <div class="rounded-lg bg-surfaceHover/35 px-2.5 py-2 space-y-1.5">
    <div class="flex items-center justify-between gap-2">
      <div class="min-w-0">
        <div class="text-micro text-textMuted">Terminal diagnostics &amp; repair</div>
        <code class="font-mono text-micro text-textPrimary break-all">{DOCTOR_FIX_COMMAND}</code>
      </div>
      <button
        type="button"
        class="gp-btn shrink-0 inline-flex items-center gap-1"
        data-size="sm"
        onclick={() => void copyDoctorCommand()}
        data-testid="doctor-copy-fix"
      >
        <Clipboard size={10} />
        Copy
      </button>
    </div>
    {#if copyNote}
      <p class="text-micro text-textMuted" role="status">{copyNote}</p>
    {/if}
  </div>
</div>
