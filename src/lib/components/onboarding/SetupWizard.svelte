<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Resumable setup wizard for optional `devmap` (DevCouncil) and `manvi` CLIs.
   * Steps: explain → source → preflight → install → verify → connect → done.
   */
  import X from "@lucide/svelte/icons/x";
  import Download from "@lucide/svelte/icons/download";
  import Check from "@lucide/svelte/icons/check";
  import ChevronLeft from "@lucide/svelte/icons/chevron-left";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Clipboard from "@lucide/svelte/icons/clipboard";
  import Terminal from "@lucide/svelte/icons/terminal";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import { invoke } from "../../ipc/invoke";
  import { describeError } from "../../ui/copy/describeFailure";
  import { LAYERS } from "../../ui/layers";
  import {
    cancelInstall,
    cloneSource,
    closeSetupWizard,
    finishSetup,
    onboardingStore,
    retryWizardLoad,
    runInstall,
    runInstallStack,
    runVerify,
    setupOutcome,
    setupStackOutcome,
    setWizardPreset,
    setWizardStep,
    setWizardTool,
    type WizardLoadDomain,
    type WizardStep,
  } from "../../tools/onboardingStore";
  import {
    bestInstallRung,
    toolStatusSummary,
    type DevcouncilInAppPreset,
    type ExternalTool,
  } from "../../tools/externalTools";
  import {
    DEVCOUNCIL_NEXT_STEPS,
    DEVCOUNCIL_PRESETS,
    MANVI_NEXT_STEPS,
    RUNG_LABELS,
    buildDevcouncilInstallCommand,
    buildManviInstallCommand,
    prereqRemediationFor,
  } from "../../tools/devcouncilInstall";
  import OtherTools from "./OtherTools.svelte";
  import AgentConnectPanel from "../AgentConnectPanel.svelte";
  import { enqueueConsoleLaunch } from "../../terminal/consoleLaunches";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { bundleInstallTip } from "../../ui/platformCopy";
  import { t } from "../../i18n/translate";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { trapFocus } from "../../ui/focusTrap";
  import { isImeComposition } from "../../keyboard/imeGuard";
  import BrandMark from "../BrandMark.svelte";

  const wizard = onboardingStore.wizard;
  const status = onboardingStore.status;
  const suite = onboardingStore.suite;
  const stackInstall = onboardingStore.stackInstall;
  const ladder = onboardingStore.ladder;
  const preflight = onboardingStore.preflight;
  const installing = onboardingStore.installing;
  const progressLine = onboardingStore.progressLine;
  const lastOutcome = onboardingStore.lastOutcome;
  const verifyByTool = onboardingStore.verifyByTool;
  const verify = onboardingStore.verify;
  const verifying = onboardingStore.verifying;
  const wizardLoadState = onboardingStore.wizardLoadState;
  const actionError = onboardingStore.actionError;

  const STEP_REQUIRED_DOMAINS: Record<WizardStep, readonly WizardLoadDomain[]> = {
    explain: ["status", "suite"],
    source: ["status"],
    preflight: ["ladder"],
    install: ["status", "suite", "ladder"],
    verify: [],
    connect: [],
    done: ["status", "config"],
  };

  const steps: { id: WizardStep; label: string }[] = [
    { id: "explain", label: t("setup.step.explain") },
    { id: "source", label: t("setup.step.source") },
    { id: "preflight", label: t("setup.step.preflight") },
    { id: "install", label: t("setup.step.install") },
    { id: "verify", label: t("setup.step.verify") },
    { id: "connect", label: t("setup.step.connect") },
    { id: "done", label: t("setup.step.done") },
  ];

  let cloneParent = $state("");
  let cloneNote = $state<string | null>(null);
  let cloning = $state(false);
  let copyNote = $state<string | null>(null);
  let copiedQuick = $state<string | null>(null);

  const isWindows = typeof navigator !== "undefined" && /Win/i.test(navigator.platform);

  const statusReady = $derived($wizardLoadState.status.phase === "ready" && $status !== null);
  const statusLoading = $derived($wizardLoadState.status.phase === "loading");
  const suiteReady = $derived($wizardLoadState.suite.phase === "ready" && $suite !== null);
  const ladderLoading = $derived($wizardLoadState.ladder.phase === "loading");
  const ladderReady = $derived($wizardLoadState.ladder.phase === "ready" && $ladder !== null);
  const preflightReady = $derived($wizardLoadState.ladder.phase === "ready" && $preflight !== null);
  const stepReadError = $derived.by(() => {
    const required = STEP_REQUIRED_DOMAINS[$wizard.step];
    const errors = required
      .map((domain) => ($wizardLoadState[domain].phase === "error" ? $wizardLoadState[domain].error : null))
      .filter((msg): msg is string => Boolean(msg));
    if (errors.length === 0) return null;
    return Array.from(new Set(errors)).join(" ");
  });

  const toolStatus = $derived(
    statusReady && $status ? ($wizard.tool === "devmap" ? $status.devmap : $status.manvi) : null,
  );
  const readyCount = $derived(
    statusReady && $status
      ? ($status.devmap.installed ? 1 : 0) + ($status.manvi.installed ? 1 : 0)
      : 0,
  );
  const coreDevcouncilReady = $derived(statusReady && Boolean($status?.devmap?.installed));
  const manviReady = $derived(statusReady && Boolean($status?.manvi?.installed));
  const coreStackReady = $derived(statusReady && coreDevcouncilReady && manviReady);
  const analysisComponents = $derived(
    suiteReady && $suite
      ? $suite.suite.components.filter((c) => ["devmap", "dcstore", "dcverify", "dcgrep"].includes(c.id))
      : [],
  );
  const analysisReadyCount = $derived(analysisComponents.filter((c) => c.installed).length);
  const analysisComplete = $derived(
    suiteReady && analysisComponents.length === 4 && analysisReadyCount === 4,
  );
  const analysisInstallReady = $derived(statusReady && Boolean($status?.devmap?.analysis_install_ready));
  const analysisInstallBlock = $derived(statusReady ? ($status?.devmap?.analysis_install_block ?? null) : null);
  const quickInstallPreset = $derived<DevcouncilInAppPreset>(
    analysisInstallReady ? "analysis" : "devmap",
  );
  const quickInstallReady = $derived(
    statusReady && (analysisInstallReady ? coreStackReady && analysisComplete : coreStackReady),
  );
  const bestRung = $derived(ladderReady ? bestInstallRung($ladder) : null);
  const selectedPresetBlocked = $derived(
    $wizard.tool === "devmap" && $wizard.preset === "analysis" && !analysisInstallReady,
  );
  const anyMissingInstallReady = $derived(
    statusReady &&
      Boolean($status) &&
      ((!coreDevcouncilReady && $status!.devmap.install_ready) ||
        (analysisInstallReady && suiteReady && !analysisComplete) ||
        (!manviReady && $status!.manvi.install_ready)),
  );
  const missingBlockedTools = $derived.by(() => {
    if (!statusReady || !$status) return [];
    const blocked = [];
    if (!coreDevcouncilReady && !$status.devmap.install_ready) blocked.push($status.devmap);
    if (!manviReady && !$status.manvi.install_ready) blocked.push($status.manvi);
    return blocked;
  });
  // Read from the typed field, never from `install_block`'s wording: the
  // backend writes its "no local checkout" block exactly when it resolved no
  // source root, which is `source_checkout === null`. With a checkout present,
  // what still blocks the local-checkout rung is the toolchain (or an
  // incomplete checkout), so that is the guidance to give.
  const missingCheckoutBlock = $derived(
    missingBlockedTools.some((tool) => !tool.source_checkout),
  );
  const missingToolchainBlock = $derived(
    missingBlockedTools.some((tool) => Boolean(tool.source_checkout)),
  );
  const stepIndex = $derived(steps.findIndex((s) => s.id === $wizard.step));
  const otherTool = $derived<ExternalTool>($wizard.tool === "devmap" ? "manvi" : "devmap");
  const otherStatus = $derived(
    statusReady && $status ? (otherTool === "devmap" ? $status.devmap : $status.manvi) : null,
  );

  const installSpec = $derived(
    $wizard.tool === "devmap"
      ? buildDevcouncilInstallCommand({
          preset: $wizard.preset,
          sourceCheckout: toolStatus?.source_checkout ?? null,
          windows: isWindows,
        })
      : buildManviInstallCommand({
          sourceCheckout: toolStatus?.source_checkout ?? null,
          windows: isWindows,
        }),
  );

  const quickChecks = $derived(
    $wizard.tool === "manvi" ? MANVI_NEXT_STEPS : DEVCOUNCIL_NEXT_STEPS,
  );
  const prereqRemediation = $derived(prereqRemediationFor($hostPlatform.os));

  const repoPath = $derived($currentRepoPath);

  async function copyInstallCommand() {
    if (!installSpec?.runnable || !installSpec.command) return;
    copyNote = (await copyText(installSpec.command))
      ? "Copied — paste into a terminal."
      : "Couldn't copy. Select the command and copy it yourself.";
  }

  async function copyQuick(key: string, command: string) {
    if (!command) return;
    copiedQuick = (await copyText(command)) ? key : null;
  }

  function runInstallInTerminal() {
    if (!installSpec?.runnable || !installSpec.command) return;
    if (!repoPath) return;
    try {
      enqueueConsoleLaunch({
        command: installSpec.command,
        argv: installSpec.argv,
        label: installSpec.label,
        timeoutSecs: installSpec.timeoutSecs,
      });
      repoStore.setTerminalOpen(true);
      copyNote = "Running in Terminal → Console.";
    } catch (e) {
      copyNote = describeError(e, "setup-wizard");
    }
  }

  async function pickCloneParent() {
    if (cloning) return;
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (picked) cloneParent = picked;
    } catch (e) {
      cloneNote = describeError(e, "setup-wizard");
    }
  }

  async function doClone() {
    if (!cloneParent || cloning) return;
    cloning = true;
    cloneNote = "Cloning…";
    try {
      cloneNote = await cloneSource($wizard.tool, cloneParent);
    } finally {
      cloning = false;
    }
  }

  async function installSelected() {
    const preferred = bestInstallRung($ladder);
    const preset =
      $wizard.tool === "devmap" && $wizard.preset === "analysis" ? "analysis" : "devmap";
    await runInstall($wizard.tool, preferred, preset);
  }

  function stepBack() {
    if (stepIndex > 0) setWizardStep(steps[stepIndex - 1].id);
  }

  function onDialogKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape" || isImeComposition(event)) return;
    event.preventDefault();
    event.stopPropagation();
    closeSetupWizard();
  }

  const stackTools = $derived<ExternalTool[]>([
    ...$stackInstall.completed,
    ...$stackInstall.failures
      .map((failure) => failure.tool)
      .filter((tool) => !$stackInstall.completed.includes(tool)),
  ]);
  const outcome = $derived(
    stackTools.length > 0
      ? setupStackOutcome($verifyByTool, stackTools)
      : setupOutcome($verify, $wizard.tool),
  );
</script>

{#snippet readFailure()}
  <div class="gp-notice" data-tone="danger" role="alert" data-testid="setup-read-error">
    <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
    <div class="min-w-0 flex-1 space-y-1.5">
      <p class="text-meta">Couldn't read the install options. {stepReadError}</p>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => retryWizardLoad($wizard.tool)}>
        Try again
      </button>
    </div>
  </div>
{/snippet}

{#if $wizard.open}
  <div
    class="gp-scrim fixed inset-0 flex items-center justify-center bg-black/45 p-4"
    style="z-index: {LAYERS.PROMPT}"
    role="presentation"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      class="gp-card w-full max-w-2xl max-h-[88vh] flex flex-col rounded-2xl border border-border bg-surface shadow-float overflow-hidden"
      role="dialog"
      aria-modal="true"
      aria-label={t("setup.dialogLabel")}
      tabindex="-1"
      onkeydown={onDialogKeydown}
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
    >
      <div class="flex items-center justify-between gap-3 bg-surfaceHover/40 px-5 py-3.5">
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-2">
            <h2 class="text-sm font-semibold text-textPrimary">{t("setup.title")}</h2>
            {#if statusReady}
              <span class="gp-chip text-micro" data-tone={readyCount === 2 ? "ok" : "neutral"} data-kind="label">
                {readyCount}/2 ready
              </span>
            {/if}
          </div>
          <p class="flex items-center gap-1.5 text-meta text-textMuted mt-0.5">
            {#if $wizard.tool === "manvi"}
              <BrandMark mark="manvi" size={14} class="shrink-0" />
            {/if}
            <span><span class="font-mono text-textMuted">{$wizard.tool}</span> — {t("setup.subtitle")}</span>
          </p>
        </div>
        <button
          type="button"
          class="rounded-md p-1.5 text-textMuted hover:bg-surfaceHover hover:text-textPrimary"
          onclick={closeSetupWizard}
          aria-label={t("setup.close")}
        >
          <X size={14} />
        </button>
      </div>

      <!-- Stepper & Tool Switcher -->
      <div class="bg-background/40 px-5 py-2.5 space-y-2.5">
        <nav aria-label="Setup steps" class="flex items-center gap-1 overflow-x-auto pb-0.5">
          {#each steps as s, idx (s.id)}
            <button
              type="button"
              aria-current={$wizard.step === s.id ? "step" : undefined}
              class="inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-micro whitespace-nowrap transition-colors {$wizard.step === s.id
                ? 'bg-accent/15 text-textPrimary font-medium'
                : idx < stepIndex
                  ? 'text-textMuted hover:bg-surfaceHover'
                  : 'text-textMuted hover:bg-surfaceHover'}"
              onclick={() => setWizardStep(s.id)}
            >
              <span class="font-mono text-micro opacity-70">{idx + 1}.</span>
              <span>{s.label}</span>
            </button>
          {/each}
        </nav>

        <div class="flex flex-wrap items-center gap-2">
          {#each (["devmap", "manvi"] as ExternalTool[]) as t (t)}
            {@const rowStatus = statusReady && $status ? (t === "devmap" ? $status.devmap : $status.manvi) : null}
            <button
              type="button"
              class="inline-flex items-center gap-2 rounded-xl border px-3 py-1.5 text-meta transition-colors {$wizard.tool === t
                ? 'border-accent/35 bg-accent/10 text-textPrimary'
                : 'border-edge bg-surface/50 text-textMuted hover:text-textPrimary'}"
              onclick={() => setWizardTool(t)}
            >
              {#if t === "manvi"}
                <BrandMark mark="manvi" size={14} class="shrink-0" />
              {/if}
              <span class="font-mono font-medium">{t}</span>
              <span class="text-micro font-sans opacity-75">
                {t === "devmap" ? "DevCouncil" : "Agent & Policy"}
              </span>
              {#if rowStatus}
                <span
                  class="gp-chip text-micro"
                  data-tone={rowStatus.installed ? "ok" : "warn"}
                  data-kind="label"
                >
                  {rowStatus.installed ? "Ready" : "Not installed"}
                </span>
              {/if}
            </button>
          {/each}
        </div>
      </div>

      <div class="flex-1 overflow-y-auto px-5 py-4 space-y-3.5 text-xs text-textMuted">
        {#if stepReadError}
          {@render readFailure()}
        {/if}

        {#if $wizard.tool === "devmap"}
          <div class="space-y-1.5">
            <p class="gp-label">DevCouncil components</p>
            <div class="grid gap-2 sm:grid-cols-3">
              {#each DEVCOUNCIL_PRESETS as p (p.id)}
                <button
                  type="button"
                  class="rounded-xl border px-3 py-2 text-left text-meta transition-colors {$wizard.preset === p.id
                    ? 'border-accent/35 bg-accent/10 text-textPrimary'
                    : 'border-edge bg-background/40 text-textMuted hover:border-edgeStrong'}"
                  onclick={() => setWizardPreset(p.id)}
                >
                  <div class="font-medium text-textPrimary">{p.label}</div>
                  <div class="text-micro text-textMuted leading-snug mt-0.5">{p.detail}</div>
                </button>
              {/each}
            </div>
          </div>
        {/if}

        {#if $wizard.step === "explain"}
          <div class="rounded-xl border border-accent/35 bg-accent/8 p-3.5 space-y-2.5" data-testid="setup-express-install">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div>
                <div class="text-meta font-semibold text-textPrimary">Quick install — DevCouncil &amp; Manvi</div>
                <p class="text-micro text-textMuted">
                  {#if analysisInstallReady}
                    Install the DevCouncil Analysis suite (DevMap, dcstore, dcverify, dcgrep, dcredact) and Manvi in one click.
                  {:else}
                    Install DevMap and Manvi in one click. The optional analysis suite can be added when Cargo and a local checkout are available.
                  {/if}
                </p>
              </div>
              <div class="flex items-center gap-1.5">
                {#if statusReady}
                  <span class="gp-chip text-micro" data-tone={coreDevcouncilReady ? "ok" : "warn"} data-kind="label">
                    DevMap {coreDevcouncilReady ? "Ready" : "Missing"}
                  </span>
                {/if}
                {#if suiteReady}
                  <span class="gp-chip text-micro" data-tone={analysisComplete ? "ok" : "neutral"} data-kind="label">
                    Analysis {analysisReadyCount}/4
                  </span>
                {/if}
                {#if statusReady}
                  <span class="gp-chip text-micro" data-tone={manviReady ? "ok" : "warn"} data-kind="label">
                    manvi {manviReady ? "Ready" : "Missing"}
                  </span>
                {:else if statusLoading}
                  <span class="text-micro text-textMuted">{t("setup.checking")}</span>
                {/if}
              </div>
            </div>

            {#if $stackInstall.active || $installing !== null}
              <div class="space-y-1.5">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-meta text-textPrimary font-medium">
                    {$stackInstall.currentLabel ?? ($installing ? `Installing ${$installing}…` : "Installing…")}
                  </span>
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => void cancelInstall()}>
                    Cancel
                  </button>
                </div>
                {#if $progressLine}
                  <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
                {/if}
              </div>
            {:else if quickInstallReady}
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span class="text-ok text-meta inline-flex items-center gap-1.5">
                  <Check size={13} />
                  {analysisComplete
                    ? "DevCouncil Analysis suite and Manvi are ready."
                    : "DevMap and Manvi are ready."}
                </span>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => setWizardStep("connect")}>
                  Connect agent
                </button>
              </div>
            {:else}
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1.5"
                  disabled={$stackInstall.active || $installing !== null || !statusReady || !anyMissingInstallReady}
                  onclick={() => void runInstallStack({ devcouncilPreset: quickInstallPreset })}
                >
                  <Download size={12} />
                  {!coreDevcouncilReady && !manviReady
                    ? "Install DevCouncil & Manvi"
                    : "Install missing components"}
                </button>
                <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("preflight")}>
                  Check prerequisites
                </button>
              </div>
              {#if statusReady && !anyMissingInstallReady}
                <p class="text-warn text-micro">
                  {#if missingCheckoutBlock && missingToolchainBlock}
                    Clone a local checkout in the Source step and install Rust/Cargo or Go in Check prerequisites, or copy a shell command in the Install step.
                  {:else if missingCheckoutBlock}
                    Clone a local checkout in the Source step first, or copy a shell command in the Install step.
                  {:else}
                    Install Rust/Cargo or Go first in Check prerequisites, or copy a shell command in the Install step.
                  {/if}
                </p>
              {/if}
            {/if}

            {#if statusReady && !analysisComplete && !analysisInstallReady}
              <p class="text-micro text-textMuted" data-testid="setup-analysis-prereq-note">
                Optional analysis suite: <span class="font-mono">dcstore</span> enables Manvi workbench runs and requires Cargo plus a local checkout until prebuilt analysis bundles ship.{#if analysisInstallBlock} ({analysisInstallBlock}){/if}
              </p>
            {/if}

            {#if $stackInstall.failures.length > 0}
              <div class="gp-notice" data-tone="warn" role="status">
                <div class="space-y-1 text-micro">
                  {#if $stackInstall.completed.length > 0}
                    <p class="text-ok">Installed {$stackInstall.completed.join(", ")}.</p>
                  {/if}
                  {#each $stackInstall.failures as failure (failure.tool)}
                    <p><span class="font-mono">{failure.tool}</span>: {failure.reason}</p>
                  {/each}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => setWizardStep("preflight")}>
                    Review prerequisites
                  </button>
                </div>
              </div>
            {/if}
          </div>

          <p class="text-meta text-textPrimary leading-relaxed">
            Optional native binaries that extend Waylode locally — Waylode's core Git, Diff, and Worktree UI works without installing any of them.
          </p>
          <div class="grid gap-2.5">
            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary">DevCouncil &amp; DevMap</div>
                <div class="flex items-center gap-1.5">
                  <span class="gp-chip text-micro" data-tone={coreDevcouncilReady ? "ok" : "neutral"} data-kind="label">
                    {coreDevcouncilReady ? "Installed" : "Code map"}
                  </span>
                  {#if !coreDevcouncilReady}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.devmap.install_ready}
                      onclick={() => void runInstall("devmap", null, "devmap")}
                    >
                      Install DevMap
                    </button>
                  {/if}
                  {#if !analysisComplete}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$stackInstall.active || $installing !== null || !analysisInstallReady}
                      title={!analysisInstallReady
                        ? (analysisInstallBlock ?? "Requires Cargo and a local DevCouncil checkout")
                        : undefined}
                      onclick={() => void runInstall("devmap", null, "analysis")}
                    >
                      Install suite
                    </button>
                  {/if}
                </div>
              </div>
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Symbol-level SQLite code map for <strong>Code → Map</strong>, callers, blast radius, and affected tests.
                Choose <strong>Analysis suite</strong> to also install <span class="font-mono">dcstore</span>, <span class="font-mono">dcverify</span>, and <span class="font-mono">dcgrep</span> for Manvi.
              </p>
              {#if statusReady && !analysisComplete && !analysisInstallReady}
                <p class="text-micro text-textMuted mt-1">
                  <span class="font-mono">dcstore</span> enables Manvi workbench runs and requires Cargo plus a local checkout until prebuilt analysis bundles ship.
                </p>
              {/if}
            </div>
            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary flex items-center gap-1.5">
                  <BrandMark mark="manvi" size={13} class="shrink-0" />
                  <span>Manvi (<span class="font-mono">manvi</span>)</span>
                </div>
                <div class="flex items-center gap-1.5">
                  <span class="gp-chip text-micro" data-tone={manviReady ? "ok" : "neutral"} data-kind="label">
                    {manviReady ? "Installed" : "Policy & AI"}
                  </span>
                  {#if !manviReady}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.manvi.install_ready}
                      onclick={() => void runInstall("manvi")}
                    >
                      Install
                    </button>
                  {/if}
                </div>
              </div>
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Provides commit/push/merge policy gates, managed agent runs, and local/cloud model orchestration via <span class="font-mono">manvi use local</span> or <span class="font-mono">manvi use cloud</span>.
                Manvi resolves <span class="font-mono">dcstore</span> from <span class="font-mono">PATH</span> for workbench runs.
              </p>
            </div>
            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="font-medium text-textPrimary">Connect your agent (MCP)</div>
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Links bundled <span class="font-mono">waylode-mcp</span> and <span class="font-mono">waylode-hook</span> into <span class="font-mono">~/.local/bin</span> for Claude Code, Codex, and Cursor without needing a Rust toolchain.
              </p>
            </div>
          </div>
          <div class="rounded-xl border border-edge/65 bg-surfaceHover/30 px-3.5 py-2.5 space-y-1 text-meta text-textMuted">
            <p>All binaries are native Go/Rust — there is no Python/uv path. Install order: PATH → prebuilt release → local checkout.</p>
            <p>Ensure <span class="font-mono">~/.local/bin</span>, <span class="font-mono">~/.cargo/bin</span>, and <span class="font-mono">~/go/bin</span> are on your shell <span class="font-mono">PATH</span>.</p>
            {#if bundleInstallTip($hostPlatform.os)}
              <p>{bundleInstallTip($hostPlatform.os)}</p>
            {/if}
          </div>

        {:else if $wizard.step === "source"}
          <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-3 space-y-2">
            {#if !statusReady}
              {#if statusLoading}
                <p class="text-meta text-textMuted">{t("setup.checking")}</p>
              {:else}
                <p class="text-meta text-textMuted">
                  Local source checkout status is unavailable until the status check succeeds.
                </p>
              {/if}
            {:else if toolStatus?.source_checkout}
              <div class="text-meta font-medium text-textPrimary">Local source checkout detected</div>
              <p class="font-mono text-micro text-textMuted break-all">{toolStatus.source_checkout}</p>
              <p class="text-meta text-textMuted">
                Waylode can build directly from this checkout without re-downloading source.
              </p>
            {:else}
              <div class="text-meta font-medium text-textPrimary">No local source checkout detected</div>
              <p class="text-meta text-textMuted leading-relaxed">
                In-app installation checks PATH, then a prebuilt release, then a local checkout. When prebuilt releases are unavailable, clone a local checkout below so Waylode can build from source in the Install step.
              </p>
            {/if}
          </div>
          <div class="flex flex-wrap gap-2 items-center">
            <button type="button" class="gp-btn text-meta inline-flex items-center gap-1.5" disabled={cloning} onclick={() => void pickCloneParent()}>
              <FolderOpen size={12} />
              Pick parent folder
            </button>
            {#if cloneParent}
              <span class="font-mono text-micro text-textMuted break-all">{cloneParent}</span>
              <button type="button" class="gp-btn text-meta" disabled={cloning} onclick={() => void doClone()}>
                {cloning ? "Cloning…" : "Clone"}
              </button>
            {/if}
          </div>
          {#if cloneNote}
            <p class="text-meta text-textMuted">{cloneNote}</p>
          {/if}

        {:else if $wizard.step === "preflight"}
          {#if preflightReady && $preflight}
            <p class="text-meta text-textMuted leading-relaxed">{$preflight.estimate}</p>
            <ul class="space-y-2">
              {#each $preflight.requirements as req, i (`${req.name}#${i}`)}
                {@const remediation = prereqRemediation[req.name]}
                <li class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5 text-meta">
                  <div class="flex items-start gap-2">
                    <span class="mt-0.5 font-mono font-semibold {req.satisfies ? 'text-ok' : 'text-warn'}">
                      {req.satisfies ? "✓" : "✗"}
                    </span>
                    <div class="min-w-0 flex-1 space-y-1">
                      <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono">
                        <span class="font-medium text-textPrimary">{remediation?.label ?? req.name}</span>
                        {#if req.version}<span class="text-textMuted">· {req.version}</span>{/if}
                      </div>
                      {#if req.path}
                        <div class="font-mono text-micro text-textMuted break-all opacity-80">{req.path}</div>
                      {/if}
                      {#if req.note}
                        <div class="text-textMuted leading-snug">{req.note}</div>
                      {/if}
                      {#if !req.satisfies && remediation}
                        <div class="pt-1 space-y-1">
                          <p class="text-micro text-textMuted">{remediation.installHint}</p>
                          {#if remediation.command}
                            <div class="flex items-center gap-2 rounded-lg bg-surfaceHover/50 px-2.5 py-1.5">
                              <code class="font-mono text-micro text-textPrimary flex-1 break-all">{remediation.command}</code>
                              <button
                                type="button"
                                class="gp-btn shrink-0 inline-flex items-center gap-1"
                                data-size="sm"
                                onclick={() => void copyQuick(`prereq:${req.name}`, remediation.command ?? "")}
                              >
                                <Clipboard size={10} />
                                {copiedQuick === `prereq:${req.name}` ? "Copied" : "Copy"}
                              </button>
                            </div>
                          {/if}
                        </div>
                      {/if}
                    </div>
                  </div>
                </li>
              {/each}
            </ul>
          {:else if ladderLoading}
            <p class="text-textMuted">{t("setup.checking")}</p>
          {/if}
          <OtherTools />

        {:else if $wizard.step === "install"}
          {#if $wizard.tool !== "devmap" || $wizard.preset !== "all"}
            {#if ladderReady && $ladder}
              <ul class="space-y-1.5">
                {#each $ladder.rungs as rung, i (`${rung.rung}#${i}`)}
                  {@const info = RUNG_LABELS[rung.rung]}
                  {@const isActiveRung = rung.rung === bestRung || (!bestRung && $ladder.selected === rung.rung)}
                  <li
                    class="rounded-xl border px-3 py-2 text-meta {rung.available
                      ? 'border-edge bg-background/40'
                      : 'border-edgeSoft opacity-70'}"
                  >
                    <div class="flex items-center justify-between gap-2">
                      <span class="font-medium text-textPrimary">{info?.title ?? rung.rung.replaceAll("_", " ")}</span>
                      {#if isActiveRung}
                        <span class="gp-chip text-micro" data-tone="ok" data-kind="label">
                          {rung.rung === bestRung ? "Next action" : "Detected"}
                        </span>
                      {/if}
                    </div>
                    <div class="text-textMuted text-micro mt-0.5">{rung.cost}{#if rung.command} · <span class="font-mono">{rung.command}</span>{/if}</div>
                    {#if rung.block}
                      <div class="text-warn text-micro mt-0.5">{rung.block}</div>
                    {/if}
                  </li>
                {/each}
              </ul>
            {:else if ladderLoading}
              <p class="text-textMuted">{t("setup.checking")}</p>
            {/if}
            {#if toolStatus}
              <p class="font-mono text-micro text-textMuted break-all">{toolStatusSummary(toolStatus)}</p>
            {/if}
            {#if $progressLine}
              <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
            {/if}
            {#if $lastOutcome && !$lastOutcome.ok}
              <div class="gp-notice" data-tone="warn" role="status">
                {$lastOutcome.reason ?? $lastOutcome.stderr}
              </div>
            {/if}
            {#if selectedPresetBlocked}
              <div class="gp-notice" data-tone="warn" role="status">
                <div class="space-y-1 text-micro">
                  <p>
                    <span class="font-mono">dcstore</span> enables Manvi workbench runs and requires Cargo plus a local checkout until prebuilt analysis bundles ship.{#if analysisInstallBlock} ({analysisInstallBlock}){/if}
                  </p>
                </div>
              </div>
            {/if}
            <div class="flex flex-wrap gap-2">
              {#if $installing === $wizard.tool}
                <button type="button" class="gp-btn text-meta" onclick={() => void cancelInstall()}>Cancel</button>
              {:else}
                <button
                  type="button"
                  class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1"
                  disabled={$installing !== null ||
                    !$ladder ||
                    !ladderReady ||
                    !bestRung ||
                    $stackInstall.active ||
                    selectedPresetBlocked}
                  title={$installing
                    ? `Installing ${$installing}…`
                    : selectedPresetBlocked
                      ? (analysisInstallBlock ?? "Requires Cargo and a local DevCouncil checkout")
                      : undefined}
                  onclick={() => void installSelected()}
                >
                  <Download size={12} />
                  {#if $wizard.tool === "devmap" && $wizard.preset === "analysis"}
                    {analysisComplete ? "Reinstall Analysis suite" : "Install Analysis suite"}
                  {:else}
                    {toolStatus?.installed ? "Reinstall" : "Install"}
                  {/if}
                </button>
                <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("verify")}>
                  Skip to verify
                </button>
              {/if}
            </div>
            {#if $lastOutcome?.ok && $lastOutcome.tool === $wizard.tool}
              <div class="gp-notice" data-tone="ok" role="status">
                <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                <div class="min-w-0 flex-1 space-y-1.5 text-meta">
                  <div>
                    Installed {$lastOutcome.tool}{$wizard.tool === "devmap" && $wizard.preset === "analysis" ? " Analysis suite" : ""}.
                    {#if $verify && $verify.tool === $wizard.tool && $verify.ok}
                      It runs and fits this version ({$verify.detail}).
                    {/if}
                  </div>
                  {#if otherStatus && !otherStatus.installed}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => {
                        setWizardTool(otherTool);
                        setWizardStep("install");
                      }}
                    >
                      Install {otherTool} next
                    </button>
                  {/if}
                </div>
              </div>
            {/if}
          {/if}

          {#if $wizard.tool === "manvi"}
            <div class="rounded-xl border border-edge/65 bg-surfaceHover/30 px-3 py-2 text-micro text-textMuted flex flex-wrap items-center justify-between gap-2">
              <span>
                Manvi's profile workbench and verification gates also use <span class="font-mono">dcstore</span>, <span class="font-mono">dcverify</span>, and <span class="font-mono">dcgrep</span> from DevCouncil's Analysis suite.
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => {
                  setWizardTool("devmap");
                  setWizardPreset("analysis");
                }}
              >
                Switch to Analysis suite
              </button>
            </div>
          {/if}

          {#if installSpec}
            <div class="rounded-xl border border-edge bg-background/50 p-3 space-y-2">
              <div class="flex items-center justify-between gap-2">
                <span class="font-medium text-textPrimary text-meta">
                  {#if $wizard.tool === "devmap" && $wizard.preset === "all"}
                    Terminal install (Full DevCouncil)
                  {:else}
                    Shell / terminal alternative
                  {/if}
                </span>
                <span class="text-micro text-textMuted">
                  {$wizard.tool === "devmap" && $wizard.preset === "all"
                    ? "Runs via Terminal / script"
                    : "Optional manual command"}
                </span>
              </div>
              {#if installSpec.note}
                <div class="gp-notice" data-tone="warn">
                  <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                  <div class="space-y-1.5 text-micro">
                    <p>{installSpec.note}</p>
                    <button type="button" class="gp-btn" data-size="sm" onclick={() => setWizardStep("source")}>
                      Go to Source step
                    </button>
                  </div>
                </div>
              {:else if installSpec.command}
                <p class="font-mono text-micro text-textPrimary bg-surfaceHover/50 rounded-lg px-2.5 py-2 break-all leading-snug">
                  {installSpec.command}
                </p>
              {/if}
              <div class="flex flex-wrap gap-2">
                <button
                  type="button"
                  class="gp-btn text-meta inline-flex items-center gap-1"
                  disabled={!installSpec.runnable}
                  title={installSpec.runnable ? "Copy the install command" : "No single shell command available for this option"}
                  onclick={() => void copyInstallCommand()}
                >
                  <Clipboard size={12} />
                  Copy command
                </button>
                {#if repoPath}
                  <button
                    type="button"
                    class="gp-btn text-meta inline-flex items-center gap-1"
                    disabled={!installSpec.runnable}
                    title={installSpec.runnable
                      ? installSpec.label
                      : "No single shell command available for this option"}
                    onclick={() => runInstallInTerminal()}
                  >
                    <Terminal size={12} />
                    Run in terminal
                  </button>
                {/if}
              </div>
              {#if !repoPath}
                <p class="text-meta text-textMuted" data-testid="no-repo-terminal-note">
                  The Console runs in a repository, so Run in terminal appears once one is open. Copy the command and paste it into any terminal now.
                </p>
              {/if}
              {#if copyNote}
                <p class="text-meta text-textMuted" role="status">{copyNote}</p>
              {/if}
            </div>
          {/if}

        {:else if $wizard.step === "verify"}
          <div class="space-y-3">
            <div class="flex flex-wrap items-center gap-2">
              <button
                type="button"
                class="gp-btn gp-btn-primary text-meta"
                disabled={$verifying}
                onclick={() => void runVerify($wizard.tool)}
              >
                {$verifying ? "Verifying…" : `Run ${$wizard.tool} verify`}
              </button>
              <span class="text-micro text-textMuted">
                Checks binary reachability and protocol/schema compatibility with Waylode.
              </span>
            </div>

            {#if $verify && $verify.tool === $wizard.tool}
              <div class="gp-notice" data-tone={$verify.ok ? "ok" : "warn"} role="status" data-testid="setup-verify-result">
                {#if $verify.ok}
                  <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                {:else}
                  <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                {/if}
                <div class="min-w-0 flex-1 space-y-1.5">
                  <div class="font-medium">{$verify.detail}</div>
                  {#if $verify.binary}
                    <div class="font-mono text-micro break-all opacity-80">{$verify.binary}</div>
                  {/if}
                  <div class="flex flex-wrap gap-1.5 pt-0.5">
                    {#if $verify.store_schema != null}
                      <span class="gp-chip font-mono text-micro" data-tone="neutral" data-kind="label">
                        store schema {$verify.store_schema}{#if $verify.expected_store_schema != null} / {$verify.expected_store_schema}{/if}
                      </span>
                    {/if}
                    {#if $verify.code_graph_schema != null}
                      <span class="gp-chip font-mono text-micro" data-tone="neutral" data-kind="label">
                        graph schema {$verify.code_graph_schema}{#if $verify.expected_code_graph_schema != null} / {$verify.expected_code_graph_schema}{/if}
                      </span>
                    {/if}
                    {#if $verify.manvi_protocol != null}
                      <span class="gp-chip font-mono text-micro" data-tone="neutral" data-kind="label">
                        protocol v{$verify.manvi_protocol}
                      </span>
                    {/if}
                    {#if $verify.manvi_posture}
                      <span class="gp-chip font-mono text-micro" data-tone="neutral" data-kind="label">
                        checks {$verify.manvi_posture}
                      </span>
                    {/if}
                  </div>
                </div>
              </div>
            {/if}

            <div class="rounded-xl border border-edge bg-background/50 p-3 space-y-2">
              <div class="gp-label">
                Recommended terminal checks ({$wizard.tool})
              </div>
              <ul class="space-y-1.5">
                {#each quickChecks as checkItem (checkItem.command)}
                  <li class="flex items-center justify-between gap-2 rounded-lg bg-surfaceHover/40 px-2.5 py-1.5">
                    <div class="min-w-0">
                      <div class="font-mono text-micro text-textPrimary">{checkItem.command}</div>
                      <div class="text-micro text-textMuted">{checkItem.detail}</div>
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0 inline-flex items-center gap-1"
                      data-size="sm"
                      onclick={() => void copyQuick(`verify:${checkItem.command}`, checkItem.command)}
                    >
                      <Clipboard size={10} />
                      {copiedQuick === `verify:${checkItem.command}` ? "Copied" : "Copy"}
                    </button>
                  </li>
                {/each}
              </ul>
            </div>
          </div>

        {:else if $wizard.step === "connect"}
          <AgentConnectPanel />

        {:else}
          {#if outcome === "passed"}
            <div class="gp-notice" data-tone="ok">
              <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
              <span>{t("setup.complete")}</span>
            </div>
          {:else}
            <p class="text-warn" data-testid="setup-done-caveat">
              {outcome === "failed"
                ? "Setup finished, but verify did not pass."
                : "Setup finished; verify was skipped."}
            </p>
          {/if}

          {#if statusReady && $status}
            <div class="grid gap-2 sm:grid-cols-2">
              {#each (["devmap", "manvi"] as ExternalTool[]) as toolId (toolId)}
                {@const st = toolId === "devmap" ? $status.devmap : $status.manvi}
                {@const report = $verifyByTool[toolId]}
                <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 flex items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="font-mono text-meta text-textPrimary font-medium">{toolId}</div>
                    <div class="text-micro text-textMuted truncate">{st.installed ? (st.version ?? "Installed") : "Not installed"}</div>
                  </div>
                  <span
                    class="gp-chip text-micro"
                    data-tone={report ? (report.ok ? "ok" : "warn") : st.installed ? "ok" : "warn"}
                    data-kind="label"
                  >
                    {#if report}
                      {report.ok ? "Verified" : "Verify failed"}
                    {:else}
                      {st.installed ? "Ready" : "Missing"}
                    {/if}
                  </span>
                </div>
              {/each}
            </div>
          {:else if statusLoading}
            <p class="text-textMuted">{t("setup.checking")}</p>
          {/if}

          <div class="flex flex-wrap gap-2 pt-1">
            {#if otherStatus && !otherStatus.installed}
              <button
                type="button"
                class="gp-btn text-meta"
                onclick={() => {
                  setWizardTool(otherTool);
                  setWizardStep("preflight");
                }}
              >
                Set up {otherTool} next
              </button>
            {/if}
            <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("connect")}>
              Connect your agent
            </button>
            <button type="button" class="gp-btn gp-btn-primary text-meta" onclick={() => void finishSetup()}>Done</button>
          </div>
        {/if}

        {#if $actionError}
          <p class="text-danger text-meta" role="alert" data-testid="setup-action-error">{$actionError}</p>
        {/if}
      </div>

      <!-- Consistent Bottom Navigation Footer -->
      {#if $wizard.step !== "done"}
        <div class="flex items-center justify-between gap-2 bg-background/30 px-5 py-2.5">
          <button
            type="button"
            class="gp-btn text-meta inline-flex items-center gap-1"
            disabled={stepIndex <= 0}
            onclick={stepBack}
          >
            <ChevronLeft size={12} />
            Back
          </button>
          <span class="text-micro text-textMuted font-mono">
            Step {stepIndex + 1} of {steps.length}
          </span>
          {#if $wizard.step === "explain"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("source")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "source"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("preflight")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "preflight"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("install")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "install"}
            <button type="button" class="gp-btn text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("verify")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "verify"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("connect")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "connect"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("done")}>
              Continue <ChevronRight size={12} />
            </button>
          {/if}
        </div>
      {/if}
    </div>
  </div>
{/if}
