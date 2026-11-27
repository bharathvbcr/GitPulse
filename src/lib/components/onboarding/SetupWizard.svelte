<script lang="ts">
  /**
   * Resumable setup wizard for optional `devmap` / `manvi` CLIs.
   * Steps: explain → source → preflight → install → verify → done.
   */
  import { X, Download, Check, ChevronRight, Clipboard, Terminal } from "@lucide/svelte";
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
    runVerify,
    setupOutcome,
    setWizardPreset,
    setWizardStep,
    setWizardTool,
    type WizardStep,
  } from "../../tools/onboardingStore";
  import {
    toolStatusSummary,
    type ExternalTool,
    type InstallRung,
  } from "../../tools/externalTools";
  import {
    DEVCOUNCIL_PRESETS,
    buildDevcouncilInstallCommand,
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
  const ladder = onboardingStore.ladder;
  const preflight = onboardingStore.preflight;
  const installing = onboardingStore.installing;
  const progressLine = onboardingStore.progressLine;
  const lastOutcome = onboardingStore.lastOutcome;
  const verify = onboardingStore.verify;
  const verifying = onboardingStore.verifying;
  const loadError = onboardingStore.loadError;
  const actionError = onboardingStore.actionError;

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
  let copyNote = $state<string | null>(null);

  const toolStatus = $derived(
    $status ? ($wizard.tool === "devmap" ? $status.devmap : $status.manvi) : null,
  );
  const repoPath = $derived($currentRepoPath);
  const installSpec = $derived(
    $wizard.tool === "devmap"
      ? buildDevcouncilInstallCommand({
          preset: $wizard.preset,
          sourceCheckout: toolStatus?.source_checkout ?? null,
          windows: typeof navigator !== "undefined" && /Win/i.test(navigator.platform),
        })
      : null,
  );

  async function copyInstallCommand() {
    if (!installSpec?.runnable || !installSpec.command) return;
    copyNote = (await copyText(installSpec.command))
      ? "Copied — paste into a terminal."
      : "Couldn't copy. Select the command and copy it yourself.";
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
    const rung = ($ladder?.selected ?? null) as InstallRung | null;
    const preferred =
      rung && rung !== "already_on_path" ? rung : ("local_checkout" as InstallRung);
    await runInstall($wizard.tool, preferred);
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
  <div class="space-y-1.5" role="alert" data-testid="setup-read-error">
    <p class="text-danger text-meta">Couldn't read the install options. {$loadError}</p>
    <button type="button" class="gp-btn text-meta" onclick={() => retryWizardLoad($wizard.tool)}>Try again</button>
  </div>
{/snippet}

{#if $wizard.open}
  <div
    class="gp-scrim fixed inset-0 flex items-center justify-center bg-black/40 p-4"
    style="z-index: {LAYERS.PROMPT}"
    role="presentation"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      class="gp-card w-full max-w-lg rounded-2xl border border-border bg-surface shadow-float"
      role="dialog"
      aria-modal="true"
      aria-label={t("setup.dialogLabel")}
      tabindex="-1"
      onkeydown={onDialogKeydown}
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
    >
      <div class="flex items-center justify-between px-4 py-3">
        <div>
          <h2 class="text-sm font-semibold text-textPrimary">{t("setup.title")}</h2>
          <p class="flex items-center gap-1.5 text-meta text-textMuted">
            {#if $wizard.tool === "manvi"}
              <BrandMark mark="manvi" size={14} class="shrink-0" />
            {/if}
            <span><span class="font-mono">{$wizard.tool}</span> — {t("setup.subtitle")}</span>
          </p>
        </div>
        <button type="button" class="p-1 text-textMuted hover:text-textPrimary" onclick={closeSetupWizard} aria-label={t("setup.close")}>
          <X size={14} />
        </button>
      </div>

      <div class="flex gap-1 px-3 py-2 overflow-x-auto">
        {#each steps as s (s.id)}
          <button
            type="button"
            class="rounded px-2 py-0.5 text-micro {$wizard.step === s.id
              ? 'bg-accent/15 text-textPrimary'
              : 'text-textMuted'}"
            onclick={() => setWizardStep(s.id)}
          >
            {s.label}
          </button>
        {/each}
      </div>

      <div class="flex gap-2 px-4 pt-3">
        {#each (["devmap", "manvi"] as ExternalTool[]) as t (t)}
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-lg border px-2 py-1 text-meta font-mono {$wizard.tool === t
              ? 'border-accent/35 bg-accent/10 text-textPrimary'
              : 'border-edge text-textMuted'}"
            onclick={() => setWizardTool(t)}
          >
            {#if t === "manvi"}
              <BrandMark mark="manvi" size={14} class="shrink-0" />
            {/if}
            <span>{t}</span>
          </button>
        {/each}
      </div>

      {#if $wizard.tool === "devmap"}
        <div class="flex flex-col gap-1 px-4 pt-3">
          <p class="text-micro text-textMuted">DevCouncil components</p>
          <div class="flex flex-wrap gap-2">
            {#each DEVCOUNCIL_PRESETS as p (p.id)}
              <button
                type="button"
                class="rounded-lg border px-2 py-1 text-left text-meta {$wizard.preset === p.id
                  ? 'border-accent/35 bg-accent/10 text-textPrimary'
                  : 'border-edge text-textMuted'}"
                onclick={() => setWizardPreset(p.id)}
              >
                <div class="font-medium">{p.label}</div>
                <div class="text-micro text-textMuted leading-snug">{p.detail}</div>
              </button>
            {/each}
          </div>
        </div>
      {/if}

      <div class="px-4 py-3 space-y-3 text-xs text-textSecondary min-h-[200px]">
        {#if $wizard.step === "explain"}
          <p>
            Optional native tools that extend Waylode — Waylode works without installing any of them.
          </p>
          <div class="grid gap-2">
            <div class="rounded-lg border border-edge bg-surfaceHover/40 px-3 py-2">
              <div class="font-medium text-textPrimary">Code Map (DevMap)</div>
              <p class="text-meta text-textMuted mt-0.5">
                The code map powers Code → Map, symbol search, callers, and blast-radius navigation.
              </p>
            </div>
            <div class="rounded-lg border border-edge bg-surfaceHover/40 px-3 py-2">
              <div class="font-medium text-textPrimary">Policy &amp; AI (Manvi)</div>
              <p class="text-meta text-textMuted mt-0.5">
                Manvi adds local policy checks for git mutations, build leases, and managed agent runs.
              </p>
            </div>
            <div class="rounded-lg border border-edge bg-surfaceHover/40 px-3 py-2">
              <div class="font-medium text-textPrimary">Connect your agent (MCP)</div>
              <p class="text-meta text-textMuted mt-0.5">
                Links bundled <span class="font-mono">waylode-mcp</span> and <span class="font-mono">waylode-hook</span> for Claude Code, Codex, and Cursor without a Rust toolchain.
              </p>
            </div>
          </div>
          <p class="text-textMuted text-meta">
            Install order: PATH → prebuilt release → cargo/go install → local checkout.
            There is no uv / Python path — these are native binaries.
          </p>
          {#if bundleInstallTip($hostPlatform.os)}
            <p class="text-textMuted text-meta">{bundleInstallTip($hostPlatform.os)}</p>
          {/if}
          <button type="button" class="gp-btn text-meta inline-flex items-center gap-1" onclick={() => setWizardStep("source")}>
            Continue <ChevronRight size={12} />
          </button>
        {:else if $wizard.step === "source"}
          {#if toolStatus?.source_checkout}
            <p>
              Source checkout: <span class="font-mono break-all">{toolStatus.source_checkout}</span>
            </p>
          {:else}
            <p class="text-textMuted">No sibling checkout detected. Clone the public repository, or pick a folder later.</p>
          {/if}
          <div class="flex flex-wrap gap-2 items-center">
            <button type="button" class="gp-btn text-meta" onclick={() => void pickCloneParent()}>
              Pick parent folder
            </button>
            {#if cloneParent}
              <span class="font-mono text-micro break-all">{cloneParent}</span>
              <button type="button" class="gp-btn text-meta" onclick={() => void doClone()}>Clone</button>
            {/if}
          </div>
          {#if cloneNote}
            <p class="text-meta text-textMuted">{cloneNote}</p>
          {/if}
          <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("preflight")}>
            Continue
          </button>
        {:else if $wizard.step === "preflight"}
          {#if $preflight}
            <p class="text-textMuted text-meta">{$preflight.estimate}</p>
            <ul class="space-y-1">
              {#each $preflight.requirements as req, i (`${req.name}#${i}`)}
                <li class="flex items-start gap-2 font-mono text-meta">
                  <span class={req.satisfies ? "text-ok" : "text-warn"}>
                    {req.satisfies ? "✓" : "✗"}
                  </span>
                  <span>
                    {req.name}
                    {#if req.version}<span class="text-textMuted"> · {req.version}</span>{/if}
                    {#if req.note}<div class="text-textMuted font-sans">{req.note}</div>{/if}
                  </span>
                </li>
              {/each}
            </ul>
          {:else if $loadError}
            {@render readFailure()}
          {:else}
            <p class="text-textMuted">{t("setup.checking")}</p>
          {/if}
          <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("install")}>
            Continue
          </button>
        {:else if $wizard.step === "install"}
          {#if $wizard.tool === "devmap" && installSpec}
            <p class="text-meta text-textMuted">
              {#if $wizard.preset === "devmap"}
                In-app Install uses Waylode’s ladder (PATH, prebuilt, cargo, checkout). Copy or run the command to install from the documented scripts instead.
              {:else}
                Analysis and full DevCouncil install in Terminal. In-app Install covers only the code map (DevMap).
              {/if}
            </p>
            <p class="font-mono text-micro text-textMuted break-all leading-snug">{installSpec.command}</p>
            <div class="flex flex-wrap gap-2">
              <button
                type="button"
                class="gp-btn text-meta inline-flex items-center gap-1"
                disabled={!installSpec.runnable}
                title={installSpec.runnable ? "Copy the install command" : "This checkout path cannot be turned into a shell command"}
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
                    : "This checkout path cannot be turned into a shell command"}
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
              <p class="text-meta text-textMuted">{copyNote}</p>
            {/if}
          {/if}
          {#if $wizard.tool !== "devmap" || $wizard.preset === "devmap"}
            {#if !$ladder && $loadError}
              {@render readFailure()}
            {/if}
            {#if $ladder}
              <ul class="space-y-1.5">
                {#each $ladder.rungs as rung, i (`${rung.rung}#${i}`)}
                  <li
                    class="rounded-lg border px-2 py-1.5 text-meta {rung.available
                      ? 'border-edge'
                      : 'border-edgeSoft opacity-70'}"
                  >
                    <div class="font-medium text-textPrimary">{rung.rung.replaceAll("_", " ")}</div>
                    <div class="text-textMuted">{rung.cost}{#if rung.command} · {rung.command}{/if}</div>
                    {#if rung.block}
                      <div class="text-warn">{rung.block}</div>
                    {/if}
                    {#if $ladder.selected === rung.rung}
                      <div class="text-accent text-micro mt-0.5">Selected</div>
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
              <p class="text-warn text-meta">
                {$lastOutcome.reason ?? $lastOutcome.stderr}
              </p>
            {/if}
            <div class="flex gap-2">
              {#if $installing === $wizard.tool}
                <button type="button" class="gp-btn text-meta" onclick={() => void cancelInstall()}>Cancel</button>
              {:else}
                <button
                  type="button"
                  class="gp-btn text-meta inline-flex items-center gap-1"
                  disabled={$installing !== null ||
                    !$ladder ||
                    (toolStatus?.installed && $ladder.selected === "already_on_path")}
                  title={$installing ? `Installing ${$installing}…` : undefined}
                  onclick={() => void installSelected()}
                >
                  <Download size={12} />
                  {toolStatus?.installed ? "Reinstall" : "Install"}
                </button>
                <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("verify")}>
                  Skip to verify
                </button>
              {/if}
            </div>
            {#if $lastOutcome?.ok}
              <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("verify")}>
                Continue to verify
              </button>
            {/if}
          {:else}
            <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("verify")}>
              Skip to verify
            </button>
          {/if}
        {:else if $wizard.step === "verify"}
          <button
            type="button"
            class="gp-btn text-meta"
            disabled={$verifying}
            onclick={() => void runVerify($wizard.tool)}
          >
            {$verifying ? "Verifying…" : "Run verify"}
          </button>
          {#if $verify && $verify.tool === $wizard.tool}
            <p class={$verify.ok ? "text-ok" : "text-warn"}>
              {$verify.detail}
            </p>
            {#if $verify.binary}
              <p class="font-mono text-micro break-all text-textMuted">{$verify.binary}</p>
            {/if}
          {/if}
          <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("connect")}>
            Continue
          </button>
        {:else if $wizard.step === "connect"}
          <AgentConnectPanel />
          <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("done")}>
            Continue
          </button>
        {:else}
          {#if outcome === "passed"}
            <div class="flex items-center gap-2 text-ok">
              <Check size={14} />
              <span>{t("setup.complete")}</span>
            </div>
          {:else}
            <p class="text-warn" data-testid="setup-done-caveat">
              {outcome === "failed"
                ? "Setup finished, but verify did not pass."
                : "Setup finished; verify was skipped."}
            </p>
          {/if}
          <div class="flex gap-2">
            <button type="button" class="gp-btn text-meta" onclick={() => setWizardStep("connect")}>
              Connect your agent
            </button>
            <button type="button" class="gp-btn text-meta" onclick={() => void finishSetup()}>Done</button>
          </div>
        {/if}
        {#if $actionError}
          <p class="text-danger text-meta" role="alert" data-testid="setup-action-error">{$actionError}</p>
        {/if}
      </div>
    </div>
  </div>
{/if}
