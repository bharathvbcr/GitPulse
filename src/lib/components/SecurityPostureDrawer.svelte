<script lang="ts">
  import { fade, fly } from "svelte/transition";
  import {
    AlertTriangle,
    Check,
    FolderPlus,
    KeyRound,
    Shield,
    ShieldAlert,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { isTauri } from "../platform";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { motionExitMs, motionMs } from "../motion/tokens";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { describeError } from "../ui/copy/describeFailure";
  import {
    FOLDER_NOT_CONFIRMED,
    refusedFolderMessage,
    type FolderPreview,
  } from "../repos/trustedFolders";
  import {
    applySecurityPreset,
    detectSecurityPreset,
    importOrgFloorBundle,
    isolationStore,
    loadIsolationState,
  } from "../stores/isolationStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { harnessStore } from "../stores/harnessStore";
  import type { SecurityPreset } from "../isolation/types";

  let {
    isOpen = false,
    repoPath = null,
    onClose,
    onOpenFullSettings,
  }: {
    isOpen?: boolean;
    repoPath?: string | null;
    onClose?: () => void;
    onOpenFullSettings?: () => void;
  } = $props();

  const view = $derived($isolationStore);
  const detectedPreset = $derived(detectSecurityPreset(view.policy));
  const harness = $derived($harnessStore);

  let selectedPreset = $state<SecurityPreset>("standard_local");
  let applying = $state(false);
  let applyFeedback = $state<string | null>(null);

  let folderBusy = $state(false);
  let folderMessage = $state<string | null>(null);
  let folderFailed = $state(false);

  let showOrgImport = $state(false);
  let orgBundlePath = $state("");
  let orgPubkeyPath = $state("");
  let orgKeyId = $state("");
  let orgImportMessage = $state<string | null>(null);

  let loadedOnOpen = false;

  $effect(() => {
    if (isOpen) {
      if (!loadedOnOpen) {
        loadedOnOpen = true;
        void loadIsolationState(repoPath);
      }
      // Pre-select the active preset if recognized, otherwise Standard Local.
      selectedPreset = detectedPreset ?? "standard_local";
      applyFeedback = null;
    } else {
      loadedOnOpen = false;
    }
  });

  const manviGateSummary = $derived.by(() => {
    const verdict = harness.lastVerdict;
    const manviState = harness.ai?.manvi?.state;
    if (verdict?.checked) {
      return `Manvi policy gate active (${verdict.status}).`;
    }
    if (manviState === "ready") {
      return "Manvi connected — repository actions are checked against your local policy gate.";
    }
    return "Manvi policy gate optional (offline-ready). Local repository trust and sandbox gates are active.";
  });

  function dismiss() {
    interfaceStore.setSecurityPosturePrompted(true);
    onClose?.();
  }

  async function applySelectedPreset() {
    if (applying) return;
    applying = true;
    applyFeedback = null;
    try {
      const res = await applySecurityPreset(selectedPreset);
      interfaceStore.setSecurityPosturePrompted(true);
      if (isTauri() && !res) {
        // Error or user declined OS confirmation; keep drawer open so they see why.
        return;
      }
      const descriptor = view.presets.find((p) => p.id === selectedPreset);
      applyFeedback = `Applied ${descriptor?.name ?? selectedPreset}.`;
      onClose?.();
    } finally {
      applying = false;
    }
  }

  async function addTrustedFolder() {
    if (folderBusy) return;
    folderBusy = true;
    folderFailed = false;
    folderMessage = null;
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (!picked) return;
      const preview = await invoke<FolderPreview>("cmd_inspect_trusted_folder", {
        path: picked,
      });
      if (preview.refused) {
        folderFailed = true;
        folderMessage = refusedFolderMessage(preview.path, preview.refused);
        return;
      }
      if (preview.trusted) {
        folderMessage = `${preview.path} is already trusted.`;
        return;
      }
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: preview.path,
        expectedIdentity: preview.identity,
      });
      folderMessage = granted ? `Trusted ${preview.path}.` : FOLDER_NOT_CONFIRMED;
    } catch (cause) {
      folderFailed = true;
      folderMessage = describeError(cause, "trusted folders");
    } finally {
      folderBusy = false;
    }
  }

  async function submitOrgBundle() {
    const bundlePath = orgBundlePath.trim();
    const pubkeyPath = orgPubkeyPath.trim();
    if (!bundlePath || !pubkeyPath) return;
    orgImportMessage = null;
    const res = await importOrgFloorBundle(bundlePath, pubkeyPath, orgKeyId.trim() || null);
    if (res) {
      orgImportMessage = res.org_id
        ? `Verified and applied Enterprise floor (${res.org_id}).`
        : "Verified and applied Enterprise floor.";
      orgBundlePath = "";
      orgPubkeyPath = "";
      orgKeyId = "";
      showOrgImport = false;
    }
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="security-posture-drawer-title"
    tabindex="-1"
    data-testid="security-posture-drawer"
    onclick={(e) => e.target === e.currentTarget && dismiss()}
    onkeydown={(e) => {
      if (isDialogEscape(e)) dismiss();
    }}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 fixed inset-0 flex justify-end select-none gp-gpu"
    style="z-index: {LAYERS.MODAL + 2}"
  >
    <aside
      use:trapFocus
      in:fly={{ x: 32, duration: motionMs("base") }}
      out:fly={{ x: 32, duration: motionExitMs("base") }}
      class="w-full max-w-md h-full gp-card shadow-float rounded-l-2xl border-l border-edge flex flex-col font-sans text-xs overflow-hidden"
    >
      <!-- Header -->
      <header class="px-5 pt-5 pb-3.5 bg-surfaceHover/20 flex items-start justify-between gap-3 shrink-0">
        <div class="flex items-start gap-2.5 min-w-0">
          <div class="rounded-lg bg-accent/15 text-accent p-1.5 shrink-0 mt-0.5">
            <ShieldCheck size={16} />
          </div>
          <div class="min-w-0">
            <h2
              id="security-posture-drawer-title"
              class="text-sm font-semibold text-textPrimary leading-tight"
            >
              Security Setup Quickstart
            </h2>
            <p class="text-meta text-textMuted mt-0.5 leading-snug">
              Choose how Waylode sandboxes agents and terminals. Everything works locally with zero sign-in.
            </p>
          </div>
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Close security quickstart drawer"
          onclick={dismiss}
        >
          <X size={15} />
        </button>
      </header>

      <!-- Body -->
      <div class="flex-1 overflow-y-auto px-5 py-4 flex flex-col gap-4">
        {#if view.floor}
          <div
            class="rounded-xl border px-3 py-2 text-micro flex items-center gap-2 {view.trustLevel === 'enterprise_enforced'
              ? 'border-accent/35 bg-accent/10 text-accent'
              : 'border-warn/35 bg-warn/10 text-warn'}"
            data-testid="drawer-floor-status"
          >
            {#if view.trustLevel === "enterprise_enforced"}
              <ShieldCheck size={14} class="shrink-0" />
              <span>
                Enterprise floor enforced: minimum <strong>{view.floor.min_posture}</strong>
                {#if view.orgId} ({view.orgId}){/if}
              </span>
            {:else}
              <ShieldAlert size={14} class="shrink-0" />
              <span>
                Local advisory floor: minimum <strong>{view.floor.min_posture}</strong>
              </span>
            {/if}
          </div>
        {/if}

        {#if view.error}
          <div class="rounded-xl border border-danger/35 bg-danger/10 px-3 py-2 text-micro text-danger flex items-center gap-1.5" role="alert">
            <AlertTriangle size={13} class="shrink-0" />
            <span>{view.error}</span>
          </div>
        {/if}

        <!-- 1. Curated Preset Selection -->
        <section class="flex flex-col gap-2" aria-label="Security presets">
          <div class="flex items-center justify-between gap-2">
            <h3 class="gp-label">1. Select security preset</h3>
            <span class="text-meta text-textMuted">Default: Standard Local</span>
          </div>
          <div class="flex flex-col gap-2" role="radiogroup" aria-label="Security presets">
            {#each view.presets as preset (preset.id)}
              {@const checked = selectedPreset === preset.id}
              <button
                type="button"
                role="radio"
                aria-checked={checked}
                data-testid={`drawer-preset-${preset.id}`}
                onclick={() => (selectedPreset = preset.id)}
                class="text-left rounded-xl border p-3 transition-colors flex flex-col gap-1 {checked
                  ? 'border-accent bg-accent/10'
                  : 'border-edge bg-surfaceHover/35 hover:border-edge/90'}"
              >
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-semibold text-textPrimary">{preset.name}</span>
                  {#if checked}
                    <span class="inline-flex items-center gap-1 text-meta font-medium text-accent">
                      <Check size={12} />
                      Selected
                    </span>
                  {/if}
                </div>
                <div class="text-meta font-medium text-textSecondary">{preset.tagline}</div>
                <p class="text-micro text-textMuted leading-snug">{preset.description}</p>
              </button>
            {/each}
          </div>
        </section>

        <!-- 2. Quick Trusted Folder Addition -->
        <section class="rounded-xl border border-edge bg-surfaceHover/25 p-3 flex flex-col gap-2">
          <div class="flex items-center justify-between gap-2">
            <div class="min-w-0">
              <h3 class="gp-label">2. Trusted code folder (optional)</h3>
              <p class="text-micro text-textMuted mt-0.5 leading-snug">
                Approve a parent folder once so repositories inside it open without per-repository prompts.
              </p>
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={folderBusy}
              onclick={() => void addTrustedFolder()}
              data-testid="drawer-add-trusted-folder"
            >
              <FolderPlus size={12} />
              <span>{folderBusy ? "Adding…" : "Add folder…"}</span>
            </button>
          </div>
          {#if folderMessage}
            <p
              class="text-micro {folderFailed ? 'text-danger' : 'text-textMuted'}"
              role={folderFailed ? "alert" : "status"}
              data-testid="drawer-trusted-folder-message"
            >
              {folderMessage}
            </p>
          {/if}
        </section>

        <!-- 3. Manvi Policy Gate Summary -->
        <section class="rounded-xl border border-edge bg-surfaceHover/25 p-3 flex flex-col gap-1" data-testid="drawer-manvi-summary">
          <div class="flex items-center gap-1.5">
            <Shield size={12} class="text-accent shrink-0" />
            <h3 class="gp-label">3. Manvi policy gate</h3>
          </div>
          <p class="text-micro text-textMuted leading-snug">{manviGateSummary}</p>
        </section>

        <!-- 4. Optional Org Signer Bundle Import -->
        <section class="rounded-xl border border-edge bg-surfaceHover/25 p-3 flex flex-col gap-2">
          <div class="flex items-center justify-between gap-2">
            <div class="flex items-center gap-1.5 min-w-0">
              <KeyRound size={12} class="text-textMuted shrink-0" />
              <span class="gp-label truncate">4. Org signer bundle (optional)</span>
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              data-testid="drawer-toggle-org-import"
              onclick={() => {
                showOrgImport = !showOrgImport;
                orgImportMessage = null;
              }}
            >
              {showOrgImport ? "Hide" : "Import…"}
            </button>
          </div>
          {#if orgImportMessage}
            <p class="text-micro text-success" role="status">{orgImportMessage}</p>
          {/if}
          {#if showOrgImport}
            <input
              type="text"
              class="gp-field font-mono text-meta"
              placeholder="Path to signed enterprise-floor.json…"
              bind:value={orgBundlePath}
              aria-label="Signed enterprise floor bundle path"
            />
            <input
              type="text"
              class="gp-field font-mono text-meta"
              placeholder="Path to Ed25519 verifying key (.pub)…"
              bind:value={orgPubkeyPath}
              aria-label="Organization verifying key path"
            />
            <input
              type="text"
              class="gp-field font-mono text-meta"
              placeholder="Optional pinned key ID…"
              bind:value={orgKeyId}
              aria-label="Optional pinned key ID"
            />
            <div class="flex justify-end">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                disabled={view.saving || !orgBundlePath.trim() || !orgPubkeyPath.trim()}
                onclick={() => void submitOrgBundle()}
                data-testid="drawer-submit-org-import"
              >
                Verify &amp; import
              </button>
            </div>
          {/if}
        </section>

        {#if applyFeedback}
          <p class="text-micro text-success" role="status">{applyFeedback}</p>
        {/if}
      </div>

      <!-- Footer -->
      <footer class="px-5 py-3.5 flex items-center justify-between gap-2 shrink-0 bg-surfaceHover/20">
        <button
          type="button"
          class="text-meta text-textMuted hover:text-textPrimary underline-offset-2 hover:underline"
          data-testid="drawer-open-full-settings"
          onclick={() => {
            interfaceStore.setSecurityPosturePrompted(true);
            onClose?.();
            onOpenFullSettings?.();
          }}
        >
          Full Security &amp; Permissions…
        </button>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={dismiss}
          >
            Skip
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={applying || view.saving}
            onclick={() => void applySelectedPreset()}
            data-testid="drawer-apply-preset"
          >
            {applying || view.saving ? "Applying…" : "Apply preset"}
          </button>
        </div>
      </footer>
    </aside>
  </div>
{/if}
