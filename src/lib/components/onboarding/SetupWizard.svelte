<script lang="ts">
  /**
   * Streamlined 3-step setup wizard for optional code map and Manvi CLIs.
   * Steps: explain (Choose capabilities) → install (Install & verify) → connect (Connect agent).
   */
  import {
    Download,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Clipboard,
    Terminal,
    TriangleAlert,
    FolderOpen,
    RefreshCw,
  } from "@lucide/svelte";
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
    setWizardPreset,
    setWizardStep,
    setWizardTool,
    type WizardStep,
  } from "../../tools/onboardingStore";
  import {
    bestInstallRung,
    toolStatusSummary,
    type ExternalTool,
  } from "../../tools/externalTools";
  import {
    DEVCOUNCIL_NEXT_STEPS,
    DEVCOUNCIL_PRESETS,
    MANVI_NEXT_STEPS,
    RUNG_LABELS,
    buildDevcouncilInstallCommand,
    buildManviInstallCommand,
    resolvePrereqRemediation,
  } from "../../tools/devcouncilInstall";
  import AgentConnectPanel from "../AgentConnectPanel.svelte";
  import { enqueueConsoleLaunch } from "../../terminal/consoleLaunches";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { bundleInstallTip } from "../../ui/platformCopy";
  import { t } from "../../i18n/translate";
  import BrandMark from "../BrandMark.svelte";
  import Dialog from "../Dialog.svelte";
  import InstallProgressBar from "./InstallProgressBar.svelte";

  const wizard = onboardingStore.wizard;
  const status = onboardingStore.status;
  const suite = onboardingStore.suite;
  const stackInstall = onboardingStore.stackInstall;
  const ladder = onboardingStore.ladder;
  const preflight = onboardingStore.preflight;
  const installing = onboardingStore.installing;
  const progressLine = onboardingStore.progressLine;
  const progress = onboardingStore.progress;
  const lastOutcome = onboardingStore.lastOutcome;
  const verify = onboardingStore.verify;
  const verifying = onboardingStore.verifying;
  const loadError = onboardingStore.loadError;
  const actionError = onboardingStore.actionError;

  const steps: { id: WizardStep; label: string }[] = [
    { id: "explain", label: t("setup.step.explain") },
    { id: "install", label: t("setup.step.install") },
    { id: "connect", label: t("setup.step.connect") },
  ];

  let cloneParent = $state("");
  let cloneNote = $state<string | null>(null);
  let copyNote = $state<string | null>(null);
  let copiedQuick = $state<string | null>(null);
  let advancedOverrideOpen = $state(false);
  let advancedOpen = $state(false);

  const isWindows = $derived($hostPlatform.os === "windows");

  function toolDisplayName(tool: ExternalTool): string {
    return tool === "devmap" ? "Code map" : "Manvi";
  }

  const toolStatus = $derived(
    $status ? ($wizard.tool === "devmap" ? $status.devmap : $status.manvi) : null,
  );
  const readyCount = $derived(
    ($status?.devmap?.installed ? 1 : 0) + ($status?.manvi?.installed ? 1 : 0),
  );
  const analysisComponents = $derived(
    $suite?.suite.components.filter((c) => ["devmap", "dcstore", "dcverify", "dcgrep"].includes(c.id)) ?? [],
  );
  const analysisReadyCount = $derived(analysisComponents.filter((c) => c.installed).length);
  const analysisComplete = $derived(
    $suite ? analysisComponents.length === 4 && analysisReadyCount === 4 : ($status?.devmap?.installed ?? false),
  );
  const devmapBundled = $derived(
    Boolean($status?.devmap?.installed && $status?.devmap?.lookup === "bundled"),
  );
  const manviBundled = $derived(
    Boolean($status?.manvi?.installed && $status?.manvi?.lookup === "bundled"),
  );
  const allBundledReady = $derived(devmapBundled && manviBundled && analysisComplete);
  const recommendedReady = $derived(
    Boolean($status?.devmap?.installed && $status?.manvi?.installed && analysisComplete),
  );
  const bestRung = $derived(bestInstallRung($ladder));
  const bestRungInfo = $derived(bestRung ? RUNG_LABELS[bestRung] : null);
  const missingPrereqs = $derived(
    $preflight ? $preflight.requirements.filter((req) => !req.satisfies) : [],
  );
  const anyMissingInstallReady = $derived(
    (!analysisComplete && ($status?.devmap?.install_ready ?? true)) ||
      (!$status?.manvi?.installed && ($status?.manvi?.install_ready ?? true)),
  );
  const stepIndex = $derived(steps.findIndex((s) => s.id === $wizard.step));
  const otherTool = $derived<ExternalTool>($wizard.tool === "devmap" ? "manvi" : "devmap");
  const otherStatus = $derived(
    $status ? (otherTool === "devmap" ? $status.devmap : $status.manvi) : null,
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
    const picked = await invoke<string | null>("cmd_pick_folder");
    if (picked) cloneParent = picked;
  }

  async function openRepositoryFromWizard() {
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (!picked) return;
      const opened = await repoStore.openRepo(picked);
      copyNote = opened
        ? "Repository opened — Run in terminal is now available."
        : "Selected folder could not be opened as a Git repository.";
    } catch (e) {
      copyNote = describeError(e, "setup-wizard");
    }
  }

  async function doClone() {
    if (!cloneParent) return;
    cloneNote = "Cloning…";
    cloneNote = await cloneSource($wizard.tool, cloneParent);
  }

  async function installSelected() {
    const preferred = bestInstallRung($ladder);
    const preset =
      $wizard.tool === "devmap" && $wizard.preset === "analysis" ? "analysis" : "devmap";
    await runInstall($wizard.tool, preferred, preset);
  }

  function openAdvancedChecks() {
    advancedOpen = true;
    setWizardStep("install");
  }

  function stepBack() {
    if (stepIndex > 0) setWizardStep(steps[stepIndex - 1].id);
  }

  const outcome = $derived(setupOutcome($verify, $wizard.tool));
</script>

{#snippet readFailure()}
  <div class="gp-notice" data-tone="danger" role="alert" data-testid="setup-read-error">
    <TriangleAlert size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
    <div class="min-w-0 flex-1 space-y-1.5">
      <p class="text-meta">Couldn't read the install options. {$loadError}</p>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => retryWizardLoad($wizard.tool)}>
        Try again
      </button>
    </div>
  </div>
{/snippet}

<Dialog
  open={$wizard.open}
  onclose={closeSetupWizard}
  size="lg"
  layer={LAYERS.PROMPT}
  cardClass="max-h-[88vh]"
  bodyClass="flex flex-col overflow-hidden p-0!"
>
  {#snippet title()}
    <span class="inline-flex flex-wrap items-center gap-2 text-sm">
      <span>{t("setup.title")}</span>
      {#if $status}
        <span class="gp-chip text-micro" data-tone={readyCount === 2 ? "ok" : "neutral"} data-kind="label">
          {readyCount}/2 ready
        </span>
      {/if}
    </span>
  {/snippet}

  {#snippet subtitle()}
    <span class="inline-flex items-center gap-1.5 text-meta text-textMuted">
      {#if $wizard.tool === "manvi"}
        <BrandMark mark="manvi" size={14} class="shrink-0" />
      {/if}
      <span><span class="font-medium text-textSecondary">{toolDisplayName($wizard.tool)}</span> — {t("setup.subtitle")}</span>
    </span>
  {/snippet}

      <!-- 3-Step Navigation & Capability Switcher -->
      <div class="bg-background/40 px-5 py-2.5 space-y-2.5">
        <nav aria-label="Setup steps" class="flex items-center gap-1 overflow-x-auto pb-0.5">
          {#each steps as s, idx (s.id)}
            <button
              type="button"
              aria-current={$wizard.step === s.id ? "step" : undefined}
              class="inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-micro whitespace-nowrap transition-colors {$wizard.step === s.id
                ? 'bg-accent/15 text-textPrimary font-medium'
                : idx < stepIndex
                  ? 'text-textSecondary hover:bg-surfaceHover'
                  : 'text-textMuted hover:bg-surfaceHover'}"
              onclick={() => setWizardStep(s.id)}
            >
              <span class="font-mono text-micro opacity-70">{idx + 1}.</span>
              <span>{s.label}</span>
            </button>
          {/each}
        </nav>

        {#if $wizard.step !== "connect"}
          <div class="flex flex-wrap items-center gap-2">
            {#each (["devmap", "manvi"] as ExternalTool[]) as t (t)}
              {@const rowStatus = $status ? (t === "devmap" ? $status.devmap : $status.manvi) : null}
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
                <span class="font-medium">{toolDisplayName(t)}</span>
                <span class="text-micro opacity-75">
                  {t === "devmap" ? "Code analysis" : "Policy & agents"}
                </span>
                {#if rowStatus}
                  <span
                    class="gp-chip text-micro"
                    data-tone={rowStatus.installed ? "ok" : "warn"}
                    data-kind="label"
                  >
                    {rowStatus.installed
                      ? rowStatus.lookup === "bundled"
                        ? "Bundled · Ready"
                        : "Ready"
                      : "Not installed"}
                  </span>
                {/if}
              </button>
            {/each}
          </div>
        {/if}
      </div>

      <div class="flex-1 overflow-y-auto px-5 py-4 space-y-3.5 text-xs text-textSecondary">
        {#if $wizard.step === "explain"}
          <!-- Step 1: Choose capabilities -->
          <div class="rounded-xl border border-accent/35 bg-accent/8 p-3.5 space-y-2.5" data-testid="setup-express-install">
            <div class="flex flex-wrap items-start justify-between gap-2" data-testid={allBundledReady ? "setup-bundled-banner" : undefined}>
              <div class="min-w-0 flex-1">
                <div class="text-meta font-semibold text-textPrimary">
                  {allBundledReady
                    ? "Optional tools included with Waylode"
                    : "Quick install — Code map & Manvi"}
                </div>
                <p class="text-micro text-textMuted mt-0.5">
                  {allBundledReady
                    ? "The code map analysis suite and Manvi ship bundled inside Waylode and are ready offline with zero setup."
                    : "Install the code map analysis suite and Manvi policy in one step. Core Git, diffs, and worktrees work without either."}
                </p>
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                {#if $suite}
                  <span class="gp-chip text-micro" data-tone={analysisComplete ? "ok" : "warn"} data-kind="label">
                    Analysis {analysisReadyCount}/4
                  </span>
                {/if}
                {#if $status}
                  <span class="gp-chip text-micro" data-tone={$status.manvi.installed ? "ok" : "warn"} data-kind="label">
                    Manvi {$status.manvi.installed ? "Ready" : "Missing"}
                  </span>
                {/if}
              </div>
            </div>

            {#if $installing !== null}
              <InstallProgressBar
                tool={$installing}
                label={$stackInstall.currentLabel ?? `Installing ${toolDisplayName($installing)}…`}
                progress={$progress}
                fallbackLine={$progressLine}
                onCancel={() => void cancelInstall()}
              />
            {:else if recommendedReady}
              <div class="flex flex-wrap items-center justify-between gap-2 pt-2">
                <span class="text-ok text-meta inline-flex items-center gap-1.5">
                  <Check size={13} />
                  {allBundledReady
                    ? "All bundled binaries verified against current Waylode schemas."
                    : "Code map analysis tools and Manvi are ready."}
                </span>
                <div class="flex items-center gap-1.5">
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => setWizardStep("install")}>
                    Run verify
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="setup-connect-agent"
                    onclick={() => setWizardStep("connect")}
                  >
                    Connect agent
                  </button>
                </div>
              </div>
            {:else}
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="gp-btn text-meta inline-flex items-center gap-1.5"
                  data-variant="primary"
                  disabled={!anyMissingInstallReady}
                  onclick={() => void runInstallStack({ devcouncilPreset: "analysis" })}
                >
                  <Download size={12} />
                  {!$status?.devmap?.installed && !$status?.manvi?.installed
                    ? "Install code map & Manvi"
                    : "Install missing components"}
                </button>
                <button type="button" class="gp-btn text-meta" onclick={openAdvancedChecks}>
                  Review prerequisites
                </button>
              </div>
              {#if $status && !anyMissingInstallReady}
                <p class="text-warn text-micro">
                  Install Rust/Cargo or Go first under Advanced options in Install &amp; verify, or copy a shell command there.
                </p>
              {/if}
            {/if}

            {#if $stackInstall.failed}
              <div class="gp-notice" data-tone="warn" role="status" data-testid="setup-retry-banner">
                <div class="space-y-1.5 text-micro">
                  <p>{$stackInstall.failed.reason}</p>
                  <div class="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      class="gp-btn inline-flex items-center gap-1"
                      data-variant="primary"
                      data-size="sm"
                      onclick={() => void runInstallStack({ devcouncilPreset: "analysis" })}
                    >
                      <RefreshCw size={11} />
                      Try download again
                    </button>
                    <button type="button" class="gp-btn" data-size="sm" onclick={openAdvancedChecks}>
                      Review prerequisites
                    </button>
                  </div>
                </div>
              </div>
            {/if}
          </div>

          {#if $wizard.tool === "devmap" && !allBundledReady}
            <div class="space-y-1.5">
              <p class="gp-label">Code map package</p>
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

          <div class="grid gap-2.5">
            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary">Code map &amp; analysis</div>
                <div class="flex items-center gap-1.5">
                  <span
                    class="gp-chip text-micro"
                    data-tone={$status?.devmap?.installed ? "ok" : $installing === "devmap" ? "accent" : "neutral"}
                    data-kind="label"
                  >
                    {#if $installing === "devmap"}
                      {$progress?.percent != null ? `Downloading ${Math.round($progress.percent)}%` : "Installing…"}
                    {:else}
                      {devmapBundled
                        ? "Bundled · Ready"
                        : $status?.devmap?.installed
                          ? "Installed"
                          : "Optional"}
                    {/if}
                  </span>
                  {#if !analysisComplete}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$installing !== null || ($status ? !$status.devmap.install_ready : false)}
                      onclick={() => void runInstall("devmap", null, "analysis")}
                    >
                      {$status?.devmap?.installed ? "Install suite" : "Install"}
                    </button>
                  {/if}
                </div>
              </div>
              {#if devmapBundled}
                <p class="font-mono text-micro text-textMuted mt-0.5">
                  DevMap, dcstore, dcverify, dcgrep · Offline ready
                </p>
              {/if}
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Symbol-level local code map for <strong>Code → Map</strong>, callers, blast radius, and affected tests.
                {#if !devmapBundled}
                  The analysis suite also installs <code class="font-mono">dcstore</code>, <code class="font-mono">dcverify</code>, and <code class="font-mono">dcgrep</code> for Manvi checks.
                {/if}
              </p>
            </div>

            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary flex items-center gap-1.5">
                  <BrandMark mark="manvi" size={13} class="shrink-0" />
                  <span>Manvi policy &amp; agents</span>
                </div>
                <div class="flex items-center gap-1.5">
                  <span
                    class="gp-chip text-micro"
                    data-tone={$status?.manvi?.installed ? "ok" : $installing === "manvi" ? "accent" : "neutral"}
                    data-kind="label"
                  >
                    {#if $installing === "manvi"}
                      {$progress?.percent != null ? `Downloading ${Math.round($progress.percent)}%` : "Installing…"}
                    {:else if $stackInstall.active && !$status?.manvi?.installed}
                      Queued
                    {:else}
                      {manviBundled
                        ? "Bundled · Ready"
                        : $status?.manvi?.installed
                          ? "Installed"
                          : "Optional"}
                    {/if}
                  </span>
                  {#if !$status?.manvi?.installed}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$installing !== null || ($status ? !$status.manvi.install_ready : false)}
                      onclick={() => void runInstall("manvi")}
                    >
                      Install
                    </button>
                  {/if}
                </div>
              </div>
              {#if manviBundled}
                <p class="font-mono text-micro text-textMuted mt-0.5">
                  manvi · Protocol verified · Offline ready
                </p>
              {/if}
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Provides commit, push, and merge policy checks, managed agent runs, and local or cloud model orchestration.
                {#if !manviBundled}
                  Configure providers via <span class="font-mono">manvi use local</span> or <span class="font-mono">manvi use cloud</span>.
                {/if}
              </p>
            </div>

            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary">Connect your agent (MCP)</div>
                <span class="gp-chip text-micro" data-tone="neutral" data-kind="label">Next step</span>
              </div>
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Links bundled <code class="font-mono">waylode-mcp</code> and <code class="font-mono">waylode-hook</code> into <code class="font-mono">~/.local/bin</code> for Claude Code, Codex, and Cursor without needing a Rust toolchain.
              </p>
            </div>
          </div>

          <div class="pt-0.5">
            <button
              type="button"
              class="w-full flex items-center justify-between gap-2 rounded-xl border border-edge bg-surfaceHover/25 hover:bg-surfaceHover/45 px-3.5 py-2 text-meta text-textMuted hover:text-textPrimary transition-colors"
              aria-expanded={advancedOverrideOpen}
              data-testid="setup-advanced-override"
              onclick={() => (advancedOverrideOpen = !advancedOverrideOpen)}
            >
              <span>Advanced: use custom binary or local source checkout</span>
              <ChevronRight
                size={14}
                class="shrink-0 transition-transform {advancedOverrideOpen ? 'rotate-90' : ''}"
              />
            </button>
            {#if advancedOverrideOpen}
              <div class="mt-2 rounded-xl border border-edge bg-surfaceHover/30 px-3.5 py-2.5 space-y-2 text-meta text-textMuted">
                <p>
                  Override bundled paths with <span class="font-mono">WAYLODE_DEVMAP_BIN</span> / <span class="font-mono">WAYLODE_MANVI_BIN</span>, saved paths in Settings, or a local source build under Advanced in Install &amp; verify.
                </p>
                <p>Prebuilt releases install directly into Waylode's app bin folder.</p>
                <p>Resolution order: explicit env → saved config → bundled binary → PATH. Source build fallback: Cargo / Go toolchain → local checkout.</p>
                {#if bundleInstallTip($hostPlatform.os)}
                  <p>{bundleInstallTip($hostPlatform.os)}</p>
                {/if}
                <div class="flex flex-wrap items-center gap-2 pt-0.5">
                  <button type="button" class="gp-btn" data-size="sm" onclick={openAdvancedChecks}>
                    Open advanced install options
                  </button>
                </div>
              </div>
            {/if}
          </div>
          <div class="pt-2 flex flex-wrap items-center justify-between gap-2" data-testid="setup-recovery-footer">
            <span class="text-micro text-textMuted">
              Prefer a manual shell install?
            </span>
            <div class="flex flex-wrap items-center gap-2">
              <button
                type="button"
                class="gp-btn text-micro inline-flex items-center gap-1"
                data-size="sm"
                disabled={!installSpec?.runnable}
                onclick={() => void copyInstallCommand()}
              >
                <Clipboard size={11} />
                Copy shell command
              </button>
              {#if repoPath}
                <button
                  type="button"
                  class="gp-btn text-micro inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!installSpec?.runnable}
                  onclick={() => runInstallInTerminal()}
                >
                  <Terminal size={11} />
                  Open in terminal
                </button>
              {:else}
                <button
                  type="button"
                  class="gp-btn text-micro inline-flex items-center gap-1"
                  data-size="sm"
                  onclick={() => void openRepositoryFromWizard()}
                >
                  <FolderOpen size={11} />
                  Open a repository
                </button>
              {/if}
            </div>
          </div>
          {#if copyNote}
            <p class="text-micro text-textMuted" role="status">{copyNote}</p>
          {/if}

        {:else if $wizard.step === "install"}
          <!-- Step 2: Install & verify (automatic defaults + expandable Advanced section) -->
          {#if $wizard.tool === "devmap"}
            <div class="space-y-1.5">
              <p class="gp-label">Code map package</p>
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

          {#if $wizard.tool !== "devmap" || $wizard.preset !== "all"}
            {#if !$ladder && $loadError}
              {@render readFailure()}
            {/if}

            <div class="rounded-xl border border-edge bg-background/50 p-3.5 space-y-2.5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="text-meta font-medium text-textPrimary">
                    Automatic install ({toolDisplayName($wizard.tool)})
                  </div>
                  <p class="text-micro text-textMuted mt-0.5">
                    {#if bestRungInfo}
                      Default method: {bestRungInfo.title}
                    {:else if $ladder}
                      Checking available install methods.
                    {:else}
                      {t("setup.checking")}
                    {/if}
                    {#if $preflight}
                      · {missingPrereqs.length === 0
                        ? "Prerequisites ready"
                        : `${missingPrereqs.length} prerequisite${missingPrereqs.length === 1 ? "" : "s"} missing`}
                    {/if}
                  </p>
                </div>
                {#if toolStatus}
                  <span class="gp-chip text-micro" data-tone={toolStatus.installed ? "ok" : "warn"} data-kind="label">
                    {toolStatus.installed
                      ? toolStatus.lookup === "bundled"
                        ? "Bundled · Ready"
                        : "Ready"
                      : "Not installed"}
                  </span>
                {/if}
              </div>

              {#if toolStatus}
                <p class="font-mono text-micro text-textMuted break-all">{toolStatusSummary(toolStatus)}</p>
              {/if}
              {#if $installing === $wizard.tool}
                <InstallProgressBar
                  tool={$wizard.tool}
                  progress={$progress}
                  fallbackLine={$progressLine}
                  onCancel={() => void cancelInstall()}
                />
              {:else if $progressLine}
                <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
              {/if}
              {#if $lastOutcome && !$lastOutcome.ok}
                <div class="gp-notice" data-tone="warn" role="status">
                  <div class="space-y-1.5 text-micro">
                    <p>{$lastOutcome.reason ?? $lastOutcome.stderr}</p>
                    {#if !$lastOutcome.cancelled && bestRung}
                      <button
                        type="button"
                        class="gp-btn inline-flex items-center gap-1"
                        data-variant="primary"
                        data-size="sm"
                        onclick={() => void installSelected()}
                      >
                        <RefreshCw size={11} />
                        Try download again
                      </button>
                    {/if}
                  </div>
                </div>
              {/if}

              <div class="flex flex-wrap gap-2">
                {#if $installing === $wizard.tool}
                  <button type="button" class="gp-btn text-meta" onclick={() => void cancelInstall()}>Cancel</button>
                {:else}
                  <button
                    type="button"
                    class="gp-btn text-meta inline-flex items-center gap-1"
                    data-variant="primary"
                    disabled={$installing !== null ||
                      !$ladder ||
                      !bestRung}
                    title={$installing ? `Installing ${toolDisplayName($installing)}…` : undefined}
                    onclick={() => void installSelected()}
                  >
                    <Download size={12} />
                    {#if $wizard.tool === "devmap" && $wizard.preset === "analysis"}
                      {analysisComplete ? "Reinstall analysis suite" : "Install analysis suite"}
                    {:else}
                      {toolStatus?.installed ? "Reinstall" : "Install"}
                    {/if}
                  </button>
                  <button
                    type="button"
                    class="gp-btn text-meta"
                    disabled={$verifying}
                    onclick={() => void runVerify($wizard.tool)}
                  >
                    {$verifying ? "Verifying…" : `Verify ${toolDisplayName($wizard.tool)}`}
                  </button>
                {/if}
              </div>

              {#if $lastOutcome?.ok && $lastOutcome.tool === $wizard.tool}
                <div class="gp-notice" data-tone="ok" role="status">
                  <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                  <div class="min-w-0 flex-1 space-y-1.5 text-meta">
                    <div>
                      Installed {toolDisplayName($lastOutcome.tool)}{$wizard.tool === "devmap" && $wizard.preset === "analysis" ? " analysis suite" : ""}.
                      {#if $verify && $verify.tool === $wizard.tool && $verify.ok}
                        Verified ({$verify.detail}).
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
                        Install {toolDisplayName(otherTool)} next
                      </button>
                    {/if}
                  </div>
                </div>
              {/if}
            </div>
          {/if}

          {#if $verify && $verify.tool === $wizard.tool}
            <div class="gp-notice" data-tone={$verify.ok ? "ok" : "warn"} role="status" data-testid="setup-verify-result">
              {#if $verify.ok}
                <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
              {:else}
                <TriangleAlert size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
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
                      map schema {$verify.code_graph_schema}{#if $verify.expected_code_graph_schema != null} / {$verify.expected_code_graph_schema}{/if}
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

          {#if $wizard.tool === "manvi"}
            <div class="rounded-xl border border-edge/65 bg-surfaceHover/30 px-3 py-2 text-micro text-textMuted flex flex-wrap items-center justify-between gap-2">
              <span>
                Manvi's profile workbench and verification gates also use <code class="font-mono">dcstore</code>, <code class="font-mono">dcverify</code>, and <code class="font-mono">dcgrep</code> from the code map analysis suite.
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
                Switch to analysis suite
              </button>
            </div>
          {/if}

          <!-- Expandable Advanced Section: prerequisites, install methods, source checkout, shell commands -->
          <div class="rounded-xl border border-edge bg-background/40 overflow-hidden" data-testid="setup-advanced-section">
            <button
              type="button"
              class="w-full px-3.5 py-2.5 flex items-center justify-between gap-2 text-left hover:bg-surfaceHover/40 transition-colors"
              aria-expanded={advancedOpen}
              onclick={() => (advancedOpen = !advancedOpen)}
            >
              <span class="flex items-center gap-1.5 text-meta font-medium text-textPrimary">
                {#if advancedOpen}
                  <ChevronDown size={13} class="text-textMuted" />
                {:else}
                  <ChevronRight size={13} class="text-textMuted" />
                {/if}
                <span>Advanced: prerequisites, source checkout &amp; shell commands</span>
              </span>
              {#if missingPrereqs.length > 0}
                <span class="gp-chip text-micro" data-tone="warn" data-kind="label">
                  {missingPrereqs.length} missing
                </span>
              {/if}
            </button>

            {#if advancedOpen}
              <div class="px-3.5 pb-3.5 pt-2.5 bg-surface/40 space-y-3.5">
                <!-- Preflight prerequisites -->
                <div class="space-y-2">
                  <div class="gp-label">Prerequisites</div>
                  {#if $preflight}
                    <p class="text-meta text-textMuted leading-relaxed">{$preflight.estimate}</p>
                    <ul class="space-y-1.5">
                      {#each $preflight.requirements as req, i (`${req.name}#${i}`)}
                        {@const remediation = resolvePrereqRemediation(req.name, $hostPlatform.os)}
                        <li class="rounded-xl border border-edge bg-background/50 px-3 py-2 text-meta">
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
                                  <p class="text-micro text-textSecondary">{remediation.installHint}</p>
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
                  {:else if $loadError}
                    {@render readFailure()}
                  {:else}
                    <p class="text-textMuted">{t("setup.checking")}</p>
                  {/if}
                </div>

                <!-- Install ladder -->
                {#if $ladder}
                  <div class="space-y-1.5">
                    <div class="gp-label">Install methods</div>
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
                                {rung.rung === bestRung ? "Selected" : "Detected"}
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
                  </div>
                {/if}

                <!-- Local source checkout -->
                <div class="space-y-2">
                  <div class="gp-label">Local source checkout</div>
                  <div class="rounded-xl border border-edge bg-background/50 px-3 py-2.5 space-y-2">
                    {#if toolStatus?.source_checkout}
                      <div class="text-meta font-medium text-textPrimary">Local source checkout detected</div>
                      <p class="font-mono text-micro text-textSecondary break-all">{toolStatus.source_checkout}</p>
                      <p class="text-meta text-textMuted">
                        Waylode can build directly from this checkout without downloading source again.
                      </p>
                    {:else}
                      <p class="text-meta text-textMuted leading-relaxed">
                        No sibling checkout detected. Cargo and Go build directly from Git by default; clone below only if you want a local checkout.
                      </p>
                    {/if}
                    <div class="flex flex-wrap gap-2 items-center">
                      <button type="button" class="gp-btn text-meta inline-flex items-center gap-1.5" onclick={() => void pickCloneParent()}>
                        <FolderOpen size={12} />
                        Pick parent folder
                      </button>
                      {#if cloneParent}
                        <span class="font-mono text-micro text-textSecondary break-all">{cloneParent}</span>
                        <button type="button" class="gp-btn text-meta" onclick={() => void doClone()}>Clone</button>
                      {/if}
                    </div>
                    {#if cloneNote}
                      <p class="text-meta text-textMuted">{cloneNote}</p>
                    {/if}
                  </div>
                </div>

                <!-- Shell / terminal command -->
                {#if installSpec}
                  <div class="rounded-xl border border-edge bg-background/50 p-3 space-y-2">
                    <div class="flex items-center justify-between gap-2">
                      <span class="font-medium text-textPrimary text-meta">
                        {$wizard.tool === "devmap" && $wizard.preset === "all"
                          ? "Terminal install (full suite)"
                          : "Shell / terminal alternative"}
                      </span>
                      <span class="text-micro text-textMuted">
                        {$wizard.tool === "devmap" && $wizard.preset === "all"
                          ? "Runs via Terminal / script"
                          : "Optional manual command"}
                      </span>
                    </div>
                    {#if installSpec.note}
                      <div class="gp-notice" data-tone="warn">
                        <TriangleAlert size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
                        <p class="text-micro">{installSpec.note}</p>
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
                      {#if !repoPath}
                        <button
                          type="button"
                          class="gp-btn text-meta inline-flex items-center gap-1"
                          data-testid="open-repo-recovery-btn"
                          onclick={() => void openRepositoryFromWizard()}
                        >
                          <FolderOpen size={12} />
                          Open a repository
                        </button>
                      {/if}
                    </div>
                    {#if !repoPath}
                      <p class="text-meta text-textMuted" data-testid="no-repo-terminal-note">
                        The Console runs in a repository, so Run in terminal appears once one is open. Copy the command above or open a repository now.
                      </p>
                    {/if}
                    {#if copyNote}
                      <p class="text-meta text-textMuted" role="status">{copyNote}</p>
                    {/if}
                  </div>
                {/if}

                <!-- Recommended terminal checks -->
                <div class="rounded-xl border border-edge bg-background/50 p-3 space-y-2">
                  <div class="gp-label">
                    Recommended terminal checks ({toolDisplayName($wizard.tool)})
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
            {/if}
          </div>

        {:else}
          <!-- Step 3: Connect agent -->
          <AgentConnectPanel />

          {#if outcome === "passed"}
            <div class="gp-notice" data-tone="ok">
              <Check size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
              <span>{t("setup.complete")}</span>
            </div>
          {:else if outcome === "failed"}
            <p class="text-warn text-meta" data-testid="setup-done-caveat">
              Setup finished, but verify did not pass.
            </p>
          {/if}

          {#if $status}
            <div class="grid gap-2 sm:grid-cols-2">
              {#each (["devmap", "manvi"] as ExternalTool[]) as toolId (toolId)}
                {@const st = toolId === "devmap" ? $status.devmap : $status.manvi}
                <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 flex items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="text-meta text-textPrimary font-medium">{toolDisplayName(toolId)}</div>
                    <div class="text-micro text-textMuted truncate">{st.installed ? (st.version ?? "Installed") : "Not installed"}</div>
                  </div>
                  <span class="gp-chip text-micro" data-tone={st.installed ? "ok" : "warn"} data-kind="label">
                    {st.installed ? "Ready" : "Missing"}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
        {/if}

        {#if $actionError}
          <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="setup-action-error">{$actionError}</div>
        {/if}
      </div>

      <!-- Consistent Bottom Navigation Footer -->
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
          <button type="button" class="gp-btn text-meta inline-flex items-center gap-1" data-variant="primary" onclick={() => setWizardStep("install")}>
            Continue <ChevronRight size={12} />
          </button>
        {:else if $wizard.step === "install"}
          <button type="button" class="gp-btn text-meta inline-flex items-center gap-1" data-variant="primary" onclick={() => setWizardStep("connect")}>
            Continue <ChevronRight size={12} />
          </button>
        {:else}
          <button type="button" class="gp-btn text-meta" data-variant="primary" onclick={() => void finishSetup()}>
            Done
          </button>
        {/if}
      </div>
</Dialog>
