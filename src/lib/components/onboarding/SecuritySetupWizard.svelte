<script lang="ts">
  /**
   * Resumable five-step Security Setup Wizard.
   *
   * Accessible from onboarding (SetupWizard, ProductTour) and Settings ->
   * Security & Permissions. Local-first with zero sign-in required; Step 5
   * (optional organization SSO / Ed25519 floor) always offers one-click skip.
   *
   * Policy weakenings go through `saveIsolationPolicy` -> `cmd_isolation_set_policy`
   * so Rust's OS-native confirmation dialog is always preserved.
   */
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    Check,
    ChevronLeft,
    ChevronRight,
    FolderLock,
    Globe,
    KeyRound,
    RefreshCw,
    Shield,
    ShieldAlert,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { trapFocus } from "../../ui/focusTrap";
  import { LAYERS } from "../../ui/layers";
  import { isImeComposition } from "../../keyboard/imeGuard";
  import { currentRepoPath } from "../../stores/repoStore";
  import {
    isolationStore,
    loadIsolationState,
    probeIsolationBackends,
    saveIsolationPolicy,
  } from "../../stores/isolationStore";
  import {
    SECURITY_WIZARD_STEPS,
    SECURITY_WIZARD_STEP_META,
    advanceSecurityWizardStep,
    closeSecurityWizard,
    completeSecurityWizard,
    previousSecurityWizardStep,
    securityWizardStore,
    setSecurityWizardStep,
    skipOrgStep,
  } from "../../stores/securityWizardStore";
  import { onboardingStore, openSetupWizard } from "../../tools/onboardingStore";
  import { hostPlatform } from "../../stores/platformStore";
  import SettingSegment from "../SettingSegment.svelte";
  import TrustedFoldersSetting from "../TrustedFoldersSetting.svelte";
  import type { EgressMode, IsolationPosture } from "../../isolation/types";

  const wizard = securityWizardStore;
  const iso = isolationStore;
  const toolStatus = onboardingStore.status;

  let domainsDraft = $state("");
  let domainsDirty = $state(false);
  let orgOidcIssuer = $state("");
  let orgFloorKeyFingerprint = $state("");
  let orgNoteSaved = $state(false);

  const POSTURE_OPTIONS: readonly {
    value: IsolationPosture;
    label: string;
    title: string;
  }[] = [
    {
      value: "contained",
      label: "Contained (Recommended)",
      title: "Provider-first sandbox (Claude/Codex/Agy) or host OS sandbox (Seatbelt/bwrap/AppContainer)",
    },
    {
      value: "container",
      label: "Container",
      title: "Ephemeral OCI container or Apple microVM with egress proxy",
    },
    {
      value: "native",
      label: "Native",
      title: "Host execution with Waylode trust, command, and hook gates only",
    },
  ];

  const EGRESS_OPTIONS: readonly {
    value: EgressMode;
    label: string;
    title: string;
  }[] = [
    {
      value: "allowlist",
      label: "Allowlist (Default)",
      title: "Permit only listed agent API and Git forge domains",
    },
    {
      value: "deny_all",
      label: "Offline",
      title: "Block all outbound network connections",
    },
    {
      value: "open",
      label: "Open",
      title: "Allow outbound network connections (requires OS confirmation when weakening)",
    },
  ];

  const stepMeta = $derived(
    SECURITY_WIZARD_STEP_META.find((s) => s.id === $wizard.step) ?? SECURITY_WIZARD_STEP_META[0],
  );
  const stepIndex = $derived(SECURITY_WIZARD_STEPS.indexOf($wizard.step));
  const hasReadyContainerBackend = $derived($iso.backends.some((b) => b.available));
  const managedFloorPathHint = $derived.by(() => {
    switch ($hostPlatform.os) {
      case "windows":
        return "%ProgramData%\\Waylode\\managed";
      case "macos":
        return "/Library/Application Support/Waylode/managed";
      default:
        return "/etc/waylode/managed";
    }
  });

  onMount(() => {
    void loadIsolationState($currentRepoPath);
  });

  $effect(() => {
    if (!domainsDirty) {
      domainsDraft = $iso.policy.egress.allowed_domains.join(", ");
    }
  });

  async function selectPosture(next: IsolationPosture) {
    await saveIsolationPolicy({ ...$iso.savedPolicy, posture: next });
  }

  async function selectEgressMode(next: EgressMode) {
    await saveIsolationPolicy({
      ...$iso.savedPolicy,
      egress: { ...$iso.savedPolicy.egress, mode: next },
    });
  }

  async function saveAllowedDomains() {
    const allowed_domains = domainsDraft
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
    domainsDirty = false;
    await saveIsolationPolicy({
      ...$iso.savedPolicy,
      egress: { ...$iso.savedPolicy.egress, allowed_domains },
    });
  }

  function handleKeydown(event: KeyboardEvent) {
    if (!$wizard.open || isImeComposition(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      closeSecurityWizard();
    }
  }

  function openSecurityHub() {
    closeSecurityWizard();
    window.dispatchEvent(
      new CustomEvent("waylode:open-settings", { detail: { section: "permissions" } }),
    );
  }

  function openManviInstall() {
    closeSecurityWizard();
    openSetupWizard("manvi", "explain");
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if $wizard.open}
  <div
    class="fixed inset-0 flex items-center justify-center p-4 bg-black/55 backdrop-blur-xs"
    style={`z-index: ${LAYERS.modal + 10};`}
    role="presentation"
    in:fade={backdropFade}
    out:fade={backdropFadeOut}
  >
    <div
      class="gp-card w-full max-w-2xl max-h-[88vh] flex flex-col overflow-hidden shadow-2xl"
      role="dialog"
      aria-modal="true"
      aria-labelledby="security-wizard-title"
      data-testid="security-setup-wizard"
      use:trapFocus
      in:scale={cardScale}
      out:scale={cardScaleOut}
    >
      <!-- Header -->
      <div class="px-5 py-4 border-b border-edge flex items-start justify-between gap-3">
        <div class="min-w-0">
          <div class="flex items-center gap-2 text-micro text-accent font-medium">
            <ShieldCheck size={14} />
            <span>Security Setup Wizard · Step {stepMeta.number} of {SECURITY_WIZARD_STEP_META.length}</span>
          </div>
          <h2 id="security-wizard-title" class="text-base font-semibold text-textPrimary mt-0.5">
            {stepMeta.title}
          </h2>
          <p class="text-micro text-textMuted mt-0.5 leading-snug">{stepMeta.summary}</p>
        </div>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          aria-label="Close Security Setup Wizard (progress is saved)"
          onclick={closeSecurityWizard}
        >
          <X size={14} />
        </button>
      </div>

      <!-- Resumable 5-step stepper -->
      <nav
        class="px-5 py-2.5 border-b border-edge bg-surfaceHover/30 flex items-center gap-1.5 overflow-x-auto"
        aria-label="Security setup steps"
      >
        {#each SECURITY_WIZARD_STEP_META as item (item.id)}
          {@const active = item.id === $wizard.step}
          {@const done = $wizard.completedSteps.includes(item.id)}
          <button
            type="button"
            class="gp-chip text-micro shrink-0 inline-flex items-center gap-1.5 cursor-pointer"
            data-tone={active ? "accent" : done ? "ok" : "neutral"}
            data-testid={`security-wizard-step-${item.id}`}
            aria-current={active ? "step" : undefined}
            onclick={() => setSecurityWizardStep(item.id)}
          >
            {#if done && !active}
              <Check size={11} />
            {:else}
              <span>{item.number}.</span>
            {/if}
            <span>{item.shortLabel}</span>
            {#if item.optional}
              <span class="opacity-70">(Optional)</span>
            {/if}
          </button>
        {/each}
      </nav>

      <!-- Step Body -->
      <div class="p-5 overflow-y-auto flex-1 space-y-4">
        {#if $iso.error}
          <div class="rounded-lg border border-danger/35 bg-danger/10 px-3 py-2 text-micro text-danger flex items-center gap-2" role="alert">
            <AlertTriangle size={14} class="shrink-0" />
            <span>{$iso.error}</span>
          </div>
        {/if}

        {#if $wizard.step === "trust"}
          <div class="space-y-3" data-testid="security-wizard-panel-trust">
            <div class="rounded-xl border border-edge bg-surfaceHover/30 p-3 text-micro text-textMuted leading-relaxed flex items-start gap-2.5">
              <FolderLock size={16} class="text-accent shrink-0 mt-0.5" />
              <div>
                <p class="text-textPrimary font-medium mb-1">Explicit trust boundary before code runs</p>
                <p>
                  Repositories whose Git config runs no external commands open for read-only browsing without prompting. Scripts, hooks, package installs, agents, and terminals require repository or parent-folder trust.
                </p>
              </div>
            </div>
            <TrustedFoldersSetting active={true} />
          </div>

        {:else if $wizard.step === "posture"}
          <div class="space-y-3" data-testid="security-wizard-panel-posture">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div>
                <div class="text-xs font-medium text-textPrimary">Default runtime isolation posture</div>
                <div class="text-micro text-textMuted">
                  Weakening posture always requires confirmation via an OS-native dialog.
                </div>
              </div>
              <SettingSegment
                ariaLabel="Security wizard runtime isolation posture"
                options={POSTURE_OPTIONS}
                value={$iso.policy.posture}
                disabled={$iso.saving}
                onselect={(next) => void selectPosture(next)}
              />
            </div>

            {#if $iso.floor}
              <div class="rounded-xl border border-accent/35 bg-accent/10 px-3 py-2 text-micro flex items-center gap-2">
                <ShieldCheck size={14} class="text-accent shrink-0" />
                <span>
                  {$iso.trustLevel === "enterprise_enforced"
                    ? `Enterprise floor active: minimum posture ${$iso.floor.min_posture}`
                    : `Local advisory floor active: minimum posture ${$iso.floor.min_posture}`}
                  {#if $iso.orgId} ({$iso.orgId}){/if}
                </span>
              </div>
            {/if}

            <!-- Live backend probing -->
            <div class="rounded-xl border border-edge bg-surfaceHover/30 p-3 space-y-2">
              <div class="flex items-center justify-between gap-2">
                <span class="gp-label flex items-center gap-1.5">
                  <Shield size={12} />
                  Live host backend probe
                </span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={$iso.probing}
                  onclick={() => void probeIsolationBackends()}
                >
                  <RefreshCw size={12} class={$iso.probing ? "animate-spin" : ""} />
                  Re-probe
                </button>
              </div>

              {#if $iso.backends.length === 0}
                <p class="text-micro text-textMuted">
                  Provider-native sandboxes (Claude, Codex, Agy) run directly under Contained posture without double-wrapping. Click Re-probe in the desktop app to inspect Docker, Podman, OrbStack, or Apple Container runtimes.
                </p>
              {:else}
                <div class="grid gap-1.5 sm:grid-cols-2">
                  {#each $iso.backends as backend (backend.kind)}
                    <div class="rounded-lg border border-edge bg-background/60 px-2.5 py-1.5 flex items-center justify-between gap-2 text-micro">
                      <span class="font-mono text-textPrimary">{backend.kind}</span>
                      <span
                        class="gp-chip text-meta"
                        data-tone={backend.available ? "ok" : "neutral"}
                      >
                        {backend.available ? (backend.version ?? "Ready") : "Unavailable"}
                      </span>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>

            {#if $iso.policy.posture === "container" && $iso.backends.length > 0 && !hasReadyContainerBackend}
              <div
                class="rounded-xl border border-danger/35 bg-danger/10 px-3 py-2.5 text-micro space-y-1"
                role="alert"
                data-testid="wizard-fail-closed-banner"
              >
                <div class="flex items-center gap-1.5 font-medium text-danger">
                  <ShieldAlert size={14} />
                  <span>Fail-closed: no container backend available</span>
                </div>
                <p class="text-textMuted leading-snug">
                  Install and start Docker, Podman, OrbStack, or Apple Container, or switch to Contained. Falling back to Native requires explicit OS confirmation.
                </p>
              </div>
            {:else if $iso.policy.posture === "contained"}
              <p class="text-micro text-textMuted leading-relaxed">
                Contained is Waylode's default posture for new workspaces: Claude, Codex, and Agy run with their native sandboxes (never double-wrapped), and other runtimes use the host OS sandbox (Seatbelt, bubblewrap, or AppContainer). If no sandbox backend is available for a runtime, Waylode fails closed instead of silently running unsandboxed.
              </p>
            {/if}
          </div>

        {:else if $wizard.step === "egress"}
          <div class="space-y-3" data-testid="security-wizard-panel-egress">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <Globe size={15} class="text-accent shrink-0" />
                <div>
                  <div class="text-xs font-medium text-textPrimary">Outbound network policy</div>
                  <div class="text-micro text-textMuted">
                    New workspaces default to Allowlist with raw IP / metadata SSRF protection enabled.
                  </div>
                </div>
              </div>
              <SettingSegment
                ariaLabel="Security wizard egress mode"
                size="sm"
                options={EGRESS_OPTIONS}
                value={$iso.policy.egress.mode}
                disabled={$iso.saving}
                onselect={(next) => void selectEgressMode(next)}
              />
            </div>

            {#if $iso.policy.egress.mode === "allowlist"}
              <div class="space-y-1.5">
                <label class="block text-micro text-textMuted" for="security-wizard-domains">
                  Allowed domains (comma-separated)
                </label>
                <div class="flex items-center gap-2">
                  <input
                    id="security-wizard-domains"
                    type="text"
                    class="gp-field text-xs flex-1"
                    bind:value={domainsDraft}
                    oninput={() => (domainsDirty = true)}
                    placeholder="api.anthropic.com, api.openai.com, github.com"
                  />
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={!domainsDirty || $iso.saving}
                    onclick={() => void saveAllowedDomains()}
                  >
                    Save domains
                  </button>
                </div>
                <p class="text-micro text-textMuted">
                  Default agent endpoints (Anthropic, OpenAI, Gemini, xAI) and GitHub are pre-populated so contained agent runs work out of the box while blocking arbitrary outbound exfiltration.
                </p>
              </div>
            {:else if $iso.policy.egress.mode === "deny_all"}
              <p class="text-micro text-textMuted">
                Offline mode disables all outbound network access for containerized and proxied sessions.
              </p>
            {:else}
              <p class="text-micro text-warn">
                Open mode permits outbound network connections. Switching from Allowlist or Offline to Open requires explicit confirmation via the OS-native dialog.
              </p>
            {/if}
          </div>

        {:else if $wizard.step === "manvi"}
          <div class="space-y-3" data-testid="security-wizard-panel-manvi">
            <div class="rounded-xl border border-edge bg-surfaceHover/30 p-3.5 space-y-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-semibold text-textPrimary">Manvi policy gate &amp; Mavi runtime containment</span>
                <span
                  class="gp-chip text-micro"
                  data-tone={$toolStatus?.manvi?.installed ? "ok" : "neutral"}
                >
                  {$toolStatus?.manvi?.installed ? ($toolStatus.manvi.version ?? "Manvi ready") : "Manvi optional"}
                </span>
              </div>
              <p class="text-micro text-textMuted leading-relaxed">
                Both managed Manvi runs and local Mavi stream-json sessions automatically enforce your active <strong class="text-textPrimary font-medium">{$iso.policy.posture}</strong> posture through Waylode's provider-first sandbox, OS sandbox, and container backends. Source code stays strictly on-device.
              </p>
              <div class="flex flex-wrap items-center gap-2 pt-1">
                {#if !$toolStatus?.manvi?.installed}
                  <button type="button" class="gp-btn" data-size="sm" onclick={openManviInstall}>
                    Install optional Manvi CLI…
                  </button>
                {/if}
                <button type="button" class="gp-btn" data-size="sm" onclick={openSecurityHub}>
                  Open Security &amp; Permissions Hub
                </button>
              </div>
            </div>
          </div>

        {:else}
          <div class="space-y-3" data-testid="security-wizard-panel-org">
            <div class="rounded-xl border border-edge bg-surfaceHover/30 p-3.5 space-y-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
                  <KeyRound size={14} class="text-accent" />
                  Optional organization floor &amp; SSO (OIDC)
                </span>
                <span class="gp-chip text-micro" data-tone="neutral">Optional · Zero sign-in</span>
              </div>
              <p class="text-micro text-textMuted leading-relaxed">
                Waylode is local-first and works completely offline without an account. If your organization distributes an Ed25519-signed posture floor bundle or standard OIDC issuer metadata, place the signed bundle in <code class="font-mono text-textPrimary">{managedFloorPathHint}</code> (admin-owned, non-writable by standard users).
              </p>
              <div class="text-micro text-textMuted">
                Current floor status:
                <strong class="text-textPrimary font-medium">
                  {$iso.trustLevel === "enterprise_enforced"
                    ? `Enterprise Enforced${$iso.orgId ? ` (${$iso.orgId})` : ""}`
                    : $iso.trustLevel === "local_advisory"
                      ? "Local Advisory"
                      : "None (local user policy)"}
                </strong>
              </div>
            </div>

            <div class="grid gap-3 sm:grid-cols-2">
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">OIDC Issuer URL (optional)</span>
                <input
                  type="url"
                  class="gp-field text-xs"
                  bind:value={orgOidcIssuer}
                  placeholder="https://sso.example.com"
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Ed25519 Floor Signer Public Key (optional)</span>
                <input
                  type="text"
                  class="gp-field text-xs font-mono"
                  bind:value={orgFloorKeyFingerprint}
                  placeholder="ed25519:..."
                />
              </label>
            </div>

            {#if orgNoteSaved}
              <p class="text-micro text-success">
                Reference recorded locally. Signed enterprise floor files are verified exclusively from the admin-owned directory above.
              </p>
            {/if}

            <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="security-wizard-skip-org"
                onclick={skipOrgStep}
              >
                Skip (stay local-first)
              </button>
              {#if orgOidcIssuer.trim() || orgFloorKeyFingerprint.trim()}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => (orgNoteSaved = true)}
                >
                  Validate reference
                </button>
              {/if}
            </div>
          </div>
        {/if}
      </div>

      <!-- Footer -->
      <div class="px-5 py-3.5 border-t border-edge bg-surfaceHover/20 flex items-center justify-between gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={stepIndex <= 0}
          onclick={previousSecurityWizardStep}
        >
          <ChevronLeft size={14} />
          Back
        </button>

        <div class="flex items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={closeSecurityWizard}
          >
            Resume later
          </button>
          {#if stepIndex < SECURITY_WIZARD_STEPS.length - 1}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-tone="accent"
              data-testid="security-wizard-next"
              onclick={advanceSecurityWizardStep}
            >
              Next
              <ChevronRight size={14} />
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-tone="accent"
              data-testid="security-wizard-finish"
              onclick={completeSecurityWizard}
            >
              <Check size={14} />
              Finish setup
            </button>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
