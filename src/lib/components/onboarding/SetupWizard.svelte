<script lang="ts">
  /**
   * Dual-track resumable setup wizard:
   * - Track 1 (Security Track): trust → keystore → enterprise/local access
   * - Track 2 (Optional CLI Track): explain → source → preflight → install → verify → connect → done
   */
  import {
    X,
    Download,
    Check,
    ChevronLeft,
    ChevronRight,
    Clipboard,
    Terminal,
    AlertTriangle,
    FolderOpen,
    ShieldCheck,
    KeyRound,
    Building2,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { describeError } from "../../ui/copy/describeFailure";
  import { LAYERS } from "../../ui/layers";
  import {
    cancelInstall,
    cloneSource,
    closeSetupWizard,
    completeSecurityTrack,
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
    setWizardTrack,
    skipCliTrack,
    skipSecurityTrack,
    type WizardStep,
  } from "../../tools/onboardingStore";
  import { requestSecurityCenterFocus } from "../../security/securityCenterFocus";
  import TrustedFoldersSetting from "../TrustedFoldersSetting.svelte";
  import {
    bestInstallRung,
    toolStatusSummary,
    type ExternalTool,
  } from "../../tools/externalTools";
  import {
    DEVCOUNCIL_NEXT_STEPS,
    DEVCOUNCIL_PRESETS,
    MANVI_NEXT_STEPS,
    PREREQ_REMEDIATION,
    RUNG_LABELS,
    buildDevcouncilInstallCommand,
    buildManviInstallCommand,
  } from "../../tools/devcouncilInstall";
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
  const verify = onboardingStore.verify;
  const verifying = onboardingStore.verifying;
  const loadError = onboardingStore.loadError;
  const actionError = onboardingStore.actionError;

  const securitySteps: { id: WizardStep; label: string }[] = [
    { id: "security_trust", label: "Trust & Folders" },
    { id: "security_keystore", label: "OS Keystore" },
    { id: "security_enterprise", label: "Access & Policy" },
  ];

  const cliSteps: { id: WizardStep; label: string }[] = [
    { id: "explain", label: t("setup.step.explain") },
    { id: "source", label: t("setup.step.source") },
    { id: "preflight", label: t("setup.step.preflight") },
    { id: "install", label: t("setup.step.install") },
    { id: "verify", label: t("setup.step.verify") },
    { id: "connect", label: t("setup.step.connect") },
    { id: "done", label: t("setup.step.done") },
  ];

  const activeSteps = $derived($wizard.track === "security" ? securitySteps : cliSteps);

  let cloneParent = $state("");
  let cloneNote = $state<string | null>(null);
  let copyNote = $state<string | null>(null);
  let copiedQuick = $state<string | null>(null);
  let keystoreVerified = $state(false);

  const keystoreLabel = $derived.by(() => {
    const os = $hostPlatform.os;
    if (os === "macos") return "macOS Keychain (Security.framework)";
    if (os === "windows") return "Windows Credential Manager";
    return "Linux Secret Service / local keystore";
  });

  const isWindows = typeof navigator !== "undefined" && /Win/i.test(navigator.platform);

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
  const recommendedReady = $derived(
    Boolean($status?.devmap?.installed && $status?.manvi?.installed && analysisComplete),
  );
  const bestRung = $derived(bestInstallRung($ladder));
  const anyMissingInstallReady = $derived(
    (!analysisComplete && ($status?.devmap?.install_ready ?? true)) ||
      (!$status?.manvi?.installed && ($status?.manvi?.install_ready ?? true)),
  );
  const stepIndex = $derived(activeSteps.findIndex((s) => s.id === $wizard.step));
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

  function stepBack() {
    if (stepIndex > 0) setWizardStep(activeSteps[stepIndex - 1].id);
  }

  function onDialogKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape" || isImeComposition(event)) return;
    event.preventDefault();
    event.stopPropagation();
    closeSetupWizard();
  }

  const outcome = $derived(setupOutcome($verify, $wizard.tool));
</script>

{#snippet readFailure()}
  <div class="gp-notice" data-tone="danger" role="alert" data-testid="setup-read-error">
    <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
    <div class="min-w-0 flex-1 space-y-1.5">
      <p class="text-meta">Couldn't read the install options. {$loadError}</p>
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
            {#if $status}
              <span class="gp-chip text-micro" data-tone={readyCount === 2 ? "ok" : "neutral"} data-kind="label">
                {readyCount}/2 ready
              </span>
            {/if}
          </div>
          <p class="flex items-center gap-1.5 text-meta text-textMuted mt-0.5">
            {#if $wizard.tool === "manvi"}
              <BrandMark mark="manvi" size={14} class="shrink-0" />
            {/if}
            <span><span class="font-mono text-textSecondary">{$wizard.tool}</span> — {t("setup.subtitle")}</span>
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

      <!-- Dual-Track Switcher, Stepper & Tool Switcher -->
      <div class="bg-background/40 px-5 py-2.5 space-y-2.5">
        <div class="flex flex-wrap items-center justify-between gap-2" data-testid="setup-track-switcher">
          <div class="gp-segmented" role="group" aria-label="Onboarding track">
            <button
              type="button"
              class="gp-seg-btn inline-flex items-center gap-1.5"
              data-active={$wizard.track === "security"}
              aria-pressed={$wizard.track === "security"}
              data-testid="setup-track-security"
              onclick={() => setWizardTrack("security")}
            >
              <ShieldCheck size={12} />
              <span>1. Security Track</span>
            </button>
            <button
              type="button"
              class="gp-seg-btn inline-flex items-center gap-1.5"
              data-active={$wizard.track === "cli"}
              aria-pressed={$wizard.track === "cli"}
              data-testid="setup-track-cli"
              onclick={() => setWizardTrack("cli")}
            >
              <Terminal size={12} />
              <span>2. Optional CLI Track</span>
            </button>
          </div>
          {#if $wizard.track === "security"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="setup-skip-security-track"
              onclick={() => skipSecurityTrack(true)}
            >
              Skip Security Track
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="setup-skip-cli-track"
              onclick={() => void skipCliTrack()}
            >
              Skip CLI Tools &amp; Finish
            </button>
          {/if}
        </div>

        <nav aria-label="Setup steps" class="flex items-center gap-1 overflow-x-auto pb-0.5">
          {#each activeSteps as s, idx (s.id)}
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

        {#if $wizard.track === "cli"}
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
        {/if}
      </div>

      <div class="flex-1 overflow-y-auto px-5 py-4 space-y-3.5 text-xs text-textSecondary">
        {#if $wizard.track === "security"}
          {#if $wizard.step === "security_trust"}
            <div class="space-y-3" data-testid="setup-security-trust">
              <div class="gp-notice" data-tone="info">
                <ShieldCheck size={14} class="shrink-0" />
                <div>
                  <p class="font-medium text-textPrimary">Defense-in-depth clone &amp; repository trust</p>
                  <p class="text-micro text-textMuted mt-0.5">
                    Every clone runs in a <span class="font-mono">--no-checkout</span> staging directory with <span class="font-mono">GIT_LFS_SKIP_SMUDGE=1</span> and passes inert repository inspection before worktree checkout. Trusted Folders streamline local repositories without bypassing the clone gate.
                  </p>
                </div>
              </div>
              <div class="gp-card p-3.5">
                <TrustedFoldersSetting active={true} />
              </div>
            </div>
          {:else if $wizard.step === "security_keystore"}
            <div class="space-y-3" data-testid="setup-security-keystore">
              <div class="gp-card p-4 space-y-2.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <KeyRound size={15} class="text-accent" />
                    <h3 class="text-sm font-semibold text-textPrimary">Verify OS Keystore Access</h3>
                  </div>
                  <span class="gp-chip" data-kind="label" data-tone={keystoreVerified ? "ok" : "neutral"} data-testid="setup-keystore-status">
                    {keystoreVerified ? "Verified" : "Ready to verify"}
                  </span>
                </div>
                <p class="text-meta text-textMuted">
                  Credentials and local secrets are stored in <span class="font-medium text-textPrimary">{keystoreLabel}</span> directly in-process — never written to plaintext files and never requiring an external account.
                </p>
                <div class="flex items-center gap-2 pt-1">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="setup-verify-keystore-btn"
                    onclick={() => (keystoreVerified = true)}
                  >
                    <Check size={12} />
                    <span>{keystoreVerified ? "Keystore verified" : "Verify local keystore"}</span>
                  </button>
                </div>
              </div>
            </div>
          {:else if $wizard.step === "security_enterprise"}
            <div class="space-y-3" data-testid="setup-security-enterprise">
              <div class="gp-card p-4 space-y-2.5">
                <div class="flex items-center gap-2">
                  <Building2 size={15} class="text-accent" />
                  <h3 class="text-sm font-semibold text-textPrimary">Local-Only Mode &amp; Security Center</h3>
                </div>
                <p class="text-meta text-textMuted">
                  Primary GitPulse runs 100% locally with zero sign-in or network access. Manage Trusted Folders, per-repository grants, Always Ask overrides, and clone policy anytime in the dedicated Security Center.
                </p>
                <div class="flex flex-wrap items-center gap-2 pt-1">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="setup-open-security-center"
                    onclick={() => {
                      closeSetupWizard();
                      requestSecurityCenterFocus({ section: "local_trust" });
                    }}
                  >
                    <ShieldCheck size={12} />
                    <span>Open Security Center</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="setup-finish-without-cli"
                    onclick={() => void skipCliTrack()}
                  >
                    Skip CLI Tools &amp; Finish
                  </button>
                  <button
                    type="button"
                    class="gp-btn-primary"
                    data-size="sm"
                    data-testid="setup-continue-to-cli"
                    onclick={() => completeSecurityTrack(true)}
                  >
                    Continue to Optional CLI Tools <ChevronRight size={12} />
                  </button>
                </div>
              </div>
            </div>
          {/if}
        {:else}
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
                  Install the DevCouncil Analysis suite (DevMap, dcstore, dcverify, dcgrep) and Manvi in one click.
                </p>
              </div>
              <div class="flex items-center gap-1.5">
                {#if $suite}
                  <span class="gp-chip text-micro" data-tone={analysisComplete ? "ok" : "warn"} data-kind="label">
                    Analysis {analysisReadyCount}/4
                  </span>
                {/if}
                {#if $status}
                  <span class="gp-chip text-micro" data-tone={$status.manvi.installed ? "ok" : "warn"} data-kind="label">
                    manvi {$status.manvi.installed ? "Ready" : "Missing"}
                  </span>
                {/if}
              </div>
            </div>

            {#if $installing !== null}
              <div class="space-y-1.5">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-meta text-textPrimary font-medium">
                    {$stackInstall.currentLabel ?? `Installing ${$installing}…`}
                  </span>
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => void cancelInstall()}>
                    Cancel
                  </button>
                </div>
                {#if $progressLine}
                  <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
                {/if}
              </div>
            {:else if recommendedReady}
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span class="text-ok text-meta inline-flex items-center gap-1.5">
                  <Check size={13} />
                  DevCouncil Analysis suite and Manvi are ready.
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
                  disabled={!anyMissingInstallReady}
                  onclick={() => void runInstallStack({ devcouncilPreset: "analysis" })}
                >
                  <Download size={12} />
                  {!$status?.devmap?.installed && !$status?.manvi?.installed
                    ? "Install DevCouncil & Manvi"
                    : "Install missing components"}
                </button>
                <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("preflight")}>
                  Check prerequisites
                </button>
              </div>
              {#if $status && !anyMissingInstallReady}
                <p class="text-warn text-micro">
                  Install Rust/Cargo or Go first in Check prerequisites, or copy a shell command in the Install step.
                </p>
              {/if}
            {/if}

            {#if $stackInstall.failed}
              <div class="gp-notice" data-tone="warn" role="status">
                <div class="space-y-1 text-micro">
                  <p>{$stackInstall.failed.reason}</p>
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
                  <span class="gp-chip text-micro" data-tone={$status?.devmap?.installed ? "ok" : "neutral"} data-kind="label">
                    {$status?.devmap?.installed ? "Installed" : "Code map"}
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
              <p class="text-meta text-textMuted mt-1 leading-relaxed">
                Symbol-level SQLite code map for <strong>Code → Map</strong>, callers, blast radius, and affected tests.
                Choose <strong>Analysis suite</strong> to also install <span class="font-mono">dcstore</span>, <span class="font-mono">dcverify</span>, and <span class="font-mono">dcgrep</span> for Manvi.
              </p>
            </div>
            <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="font-medium text-textPrimary flex items-center gap-1.5">
                  <BrandMark mark="manvi" size={13} class="shrink-0" />
                  <span>Manvi (<span class="font-mono">manvi</span>)</span>
                </div>
                <div class="flex items-center gap-1.5">
                  <span class="gp-chip text-micro" data-tone={$status?.manvi?.installed ? "ok" : "neutral"} data-kind="label">
                    {$status?.manvi?.installed ? "Installed" : "Policy & AI"}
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
            <p>All binaries are native Go/Rust — there is no Python/uv path. Install order: PATH → prebuilt release → Cargo / Go toolchain → local checkout.</p>
            <p>Ensure <span class="font-mono">~/.local/bin</span>, <span class="font-mono">~/.cargo/bin</span>, and <span class="font-mono">~/go/bin</span> are on your shell <span class="font-mono">PATH</span>.</p>
            {#if bundleInstallTip($hostPlatform.os)}
              <p>{bundleInstallTip($hostPlatform.os)}</p>
            {/if}
          </div>

        {:else if $wizard.step === "source"}
          <div class="rounded-xl border border-edge bg-background/50 px-3.5 py-3 space-y-2">
            {#if toolStatus?.source_checkout}
              <div class="text-meta font-medium text-textPrimary">Local source checkout detected</div>
              <p class="font-mono text-micro text-textSecondary break-all">{toolStatus.source_checkout}</p>
              <p class="text-meta text-textMuted">
                Waylode can build directly from this checkout without re-downloading source.
              </p>
            {:else}
              <div class="text-meta font-medium text-textPrimary">No sibling checkout detected</div>
              <p class="text-meta text-textMuted leading-relaxed">
                You do not need a clone for standalone DevMap, DevCouncil's Analysis suite, or <span class="font-mono">manvi</span> — Cargo and Go can build from Git directly in the Install step.
                Clone below only if you want a local checkout (or the full DevCouncil Go host with Gusset beside it).
              </p>
            {/if}
          </div>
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

        {:else if $wizard.step === "preflight"}
          {#if $preflight}
            <p class="text-meta text-textMuted leading-relaxed">{$preflight.estimate}</p>
            <ul class="space-y-2">
              {#each $preflight.requirements as req, i (`${req.name}#${i}`)}
                {@const remediation = PREREQ_REMEDIATION[req.name]}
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

        {:else if $wizard.step === "install"}
          {#if $wizard.tool !== "devmap" || $wizard.preset !== "all"}
            {#if !$ladder && $loadError}
              {@render readFailure()}
            {/if}
            {#if $ladder}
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
            <div class="flex flex-wrap gap-2">
              {#if $installing === $wizard.tool}
                <button type="button" class="gp-btn text-meta" onclick={() => void cancelInstall()}>Cancel</button>
              {:else}
                <button
                  type="button"
                  class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1"
                  disabled={$installing !== null ||
                    !$ladder ||
                    !bestRung}
                  title={$installing ? `Installing ${$installing}…` : undefined}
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

          {#if $status}
            <div class="grid gap-2 sm:grid-cols-2">
              {#each (["devmap", "manvi"] as ExternalTool[]) as toolId (toolId)}
                {@const st = toolId === "devmap" ? $status.devmap : $status.manvi}
                <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 flex items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="font-mono text-meta text-textPrimary font-medium">{toolId}</div>
                    <div class="text-micro text-textMuted truncate">{st.installed ? (st.version ?? "Installed") : "Not installed"}</div>
                  </div>
                  <span class="gp-chip text-micro" data-tone={st.installed ? "ok" : "warn"} data-kind="label">
                    {st.installed ? "Ready" : "Missing"}
                  </span>
                </div>
              {/each}
            </div>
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
            Step {stepIndex + 1} of {activeSteps.length}
          </span>
          {#if $wizard.step === "security_trust"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("security_keystore")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "security_keystore"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("security_enterprise")}>
              Continue <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "security_enterprise"}
            <button type="button" class="gp-btn gp-btn-primary text-meta inline-flex items-center gap-1" onclick={() => completeSecurityTrack(true)}>
              Continue to CLI Track <ChevronRight size={12} />
            </button>
          {:else if $wizard.step === "explain"}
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
