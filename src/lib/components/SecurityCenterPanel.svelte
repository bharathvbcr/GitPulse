<script lang="ts">
  /**
   * Shared Security Center workspace surface (`WORKSPACE_PANEL_REGISTRY.security_center`).
   *
   * Operates in free, sign-in-free local mode in Primary GitPulse:
   * - Local Trust: Trusted Folders, per-repository trust grants, and `always_ask` overrides.
   * - Clone Policy: Two-phase staging clone gate (`--no-checkout` + `GIT_LFS_SKIP_SMUDGE=1`
   *   + `inert::assess_repository`) and local checkout defaults.
   */
  import { onMount, untrack } from "svelte";
  import {
    CheckCircle2,
    Download,
    RefreshCw,
    Shield,
    ShieldAlert,
    ShieldCheck,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { describeError } from "../ui/copy/describeFailure";
  import { clonePolicyStore } from "../security/clonePolicyStore";
  import {
    evaluateSectionAccess,
    visibleSectionsForMode,
    type SecurityCenterMode,
    type SecuritySectionId,
  } from "../security/policyEngine";
  import {
    securityCenterFocusRequest,
    takeSecurityCenterFocus,
  } from "../security/securityCenterFocus";
  import type { TrustInventory } from "../security/types";
  import type { TrustPreview } from "../repos/repositoryTrust";
  import Checkbox from "./Checkbox.svelte";
  import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";

  let {
    mode = "local",
    initialSection = "local_trust",
    initialInventory = null,
  }: {
    mode?: SecurityCenterMode;
    initialSection?: SecuritySectionId;
    initialInventory?: TrustInventory | null;
  } = $props();

  const sections = $derived(visibleSectionsForMode(mode));
  let activeSection = $state<SecuritySectionId>(untrack(() => initialSection));
  let inventory = $state<TrustInventory | null>(untrack(() => initialInventory));
  let loading = $state(false);
  let busyPath = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let error = $state<string | null>(null);

  const activeAccess = $derived(
    evaluateSectionAccess(activeSection, {
      mode,
      signedIn: false,
      role: "local",
    }),
  );

  async function refreshInventory() {
    loading = true;
    error = null;
    try {
      inventory = await invoke<TrustInventory>("cmd_list_trust_inventory");
    } catch (cause) {
      error = describeError(cause, "security center");
    } finally {
      loading = false;
    }
  }

  async function revokeGrant(repoPath: string) {
    if (busyPath) return;
    busyPath = repoPath;
    error = null;
    notice = null;
    try {
      await invoke("cmd_revoke_repository_trust", { repoPath });
      notice = `Revoked trust for ${repoPath} and recorded an Always Ask override.`;
      await refreshInventory();
    } catch (cause) {
      error = describeError(cause, "security center");
    } finally {
      busyPath = null;
    }
  }

  async function approveAlwaysAsk(repoPath: string) {
    if (busyPath) return;
    busyPath = repoPath;
    error = null;
    notice = null;
    try {
      const preview = await invoke<TrustPreview>("cmd_repository_trust", { repoPath });
      await invoke("cmd_grant_repository_trust", {
        repoPath: preview.path,
        expectedIdentity: preview.identity,
      });
      notice = `Granted repository trust for ${preview.path}.`;
      await refreshInventory();
    } catch (cause) {
      error = describeError(cause, "security center");
    } finally {
      busyPath = null;
    }
  }

  $effect(() => {
    if (!$securityCenterFocusRequest) return;
    const req = takeSecurityCenterFocus();
    if (!req?.section) return;
    if (sections.some((s) => s.id === req.section)) {
      activeSection = req.section;
    }
  });

  onMount(() => {
    if (!initialInventory) {
      void refreshInventory();
    }
  });
</script>

<div
  class="flex flex-1 min-h-0 overflow-hidden bg-background text-textPrimary"
  data-testid="security-center-workspace"
  data-mode={mode}
>
  <aside
    class="w-60 shrink-0 bg-surface/40 p-3 flex flex-col gap-2 overflow-y-auto"
    data-testid="security-center-rail"
    aria-label="Security Center sections"
  >
    <div class="flex items-center justify-between gap-2 px-1.5 py-1">
      <div class="flex items-center gap-2 min-w-0">
        <ShieldCheck size={15} class="text-accent shrink-0" />
        <span class="text-xs font-semibold truncate">Security Center</span>
      </div>
      <span class="gp-chip" data-kind="label" data-tone="ok" data-testid="security-center-mode-badge">
        Local
      </span>
    </div>

    <p class="px-1.5 text-micro text-textMuted">
      Free, offline local trust &amp; staging clone protection. No sign-in required.
    </p>

    <nav class="flex flex-col gap-1 mt-1" aria-label="Security Center navigation">
      {#each sections as section (section.id)}
        <button
          type="button"
          class="text-left px-2.5 py-2 rounded-xl transition-colors flex flex-col gap-0.5 border {activeSection === section.id
            ? 'bg-accent/12 border-accent/35 text-textPrimary'
            : 'border-transparent hover:bg-surfaceHover/60 text-textMuted'}"
          aria-current={activeSection === section.id ? "page" : undefined}
          data-testid="security-center-nav-{section.id}"
          onclick={() => (activeSection = section.id)}
        >
          <span class="text-xs font-medium text-textPrimary">{section.label}</span>
          <span class="text-micro text-textMuted line-clamp-2">{section.summary}</span>
        </button>
      {/each}
    </nav>
  </aside>

  <main class="flex-1 min-w-0 overflow-y-auto p-5 space-y-4">
    <div class="flex items-center justify-between gap-3 flex-wrap">
      <div>
        <h2 class="text-sm font-semibold text-textPrimary flex items-center gap-2">
          <Shield size={15} class="text-accent" />
          <span>{sections.find((s) => s.id === activeSection)?.label ?? "Security Center"}</span>
        </h2>
        <p class="text-meta text-textMuted mt-0.5">
          {sections.find((s) => s.id === activeSection)?.summary ?? ""}
        </p>
      </div>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading}
        onclick={refreshInventory}
        data-testid="security-center-refresh"
      >
        <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    </div>

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="security-center-error">
        <ShieldAlert size={14} class="shrink-0" />
        <span>{error}</span>
      </div>
    {/if}

    {#if notice}
      <div class="gp-notice" data-tone="info" role="status" data-testid="security-center-notice">
        <CheckCircle2 size={14} class="shrink-0" />
        <span>{notice}</span>
      </div>
    {/if}

    {#if activeSection === "local_trust" && activeAccess.visible}
      <div class="space-y-4" data-testid="security-center-section-local_trust">
        <section class="gp-card p-4">
          <TrustedFoldersSetting active={true} />
        </section>

        <section class="gp-card p-4 space-y-2.5" data-testid="security-center-repo-grants">
          <div class="flex items-center justify-between gap-2">
            <h3 class="gp-label">Per-repository trust grants</h3>
            <span class="gp-chip" data-kind="count" data-tone="neutral">
              {inventory?.grants.length ?? 0}
            </span>
          </div>
          <p class="text-micro text-textMuted">
            Repositories explicitly approved via native confirmation. Revoking moves the repository to Always Ask.
          </p>
          {#if !inventory || inventory.grants.length === 0}
            <p class="text-micro text-textMuted" data-testid="security-center-grants-empty">
              No explicit per-repository grants recorded.
            </p>
          {:else}
            <ul class="space-y-1.5">
              {#each inventory.grants as grant (grant.repository)}
                <li class="flex items-center gap-2 text-meta py-1.5 px-2.5 rounded-lg bg-surfaceHover/35 border border-edge">
                  <div class="min-w-0 flex-1">
                    <div class="font-mono text-xs truncate" title={grant.approved}>{grant.approved}</div>
                    <div class="text-micro text-textMuted">
                      {grant.live ? `Granted via ${grant.granted_by}` : "Stale record (directory moved or recreated)"}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busyPath !== null}
                    onclick={() => revokeGrant(grant.approved)}
                    data-testid="security-center-revoke-grant"
                  >
                    Revoke
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </section>

        <section class="gp-card p-4 space-y-2.5" data-testid="security-center-always-ask">
          <div class="flex items-center justify-between gap-2">
            <h3 class="gp-label">Always Ask overrides</h3>
            <span class="gp-chip" data-kind="count" data-tone="warn">
              {inventory?.always_ask.length ?? 0}
            </span>
          </div>
          <p class="text-micro text-textMuted">
            Repositories explicitly set to Always Ask. Neither inert admission nor Trusted Folders can auto-approve them until you confirm a new grant.
          </p>
          {#if !inventory || inventory.always_ask.length === 0}
            <p class="text-micro text-textMuted" data-testid="security-center-always-ask-empty">
              No Always Ask overrides recorded.
            </p>
          {:else}
            <ul class="space-y-1.5">
              {#each inventory.always_ask as entry (entry.repository)}
                <li class="flex items-center gap-2 text-meta py-1.5 px-2.5 rounded-lg bg-surfaceHover/35 border border-edge">
                  <div class="min-w-0 flex-1">
                    <div class="font-mono text-xs truncate" title={entry.repository}>{entry.repository}</div>
                    <div class="text-micro text-textMuted">
                      {entry.live ? "Active override" : "Stale override"}
                    </div>
                  </div>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busyPath !== null || !entry.live}
                    onclick={() => approveAlwaysAsk(entry.repository)}
                    data-testid="security-center-approve-always-ask"
                  >
                    Grant trust…
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </section>
      </div>
    {:else if activeSection === "clone_policy" && activeAccess.visible}
      <div class="space-y-4" data-testid="security-center-section-clone_policy">
        <section class="gp-card p-4 space-y-3">
          <div class="flex items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <Download size={14} class="text-accent" />
              <h3 class="gp-label">Two-phase staging clone gate</h3>
            </div>
            <span class="gp-chip" data-kind="label" data-tone="ok" data-testid="clone-gate-enforced-badge">
              Always enforced
            </span>
          </div>
          <p class="text-micro text-textMuted">
            Every clone first fetches metadata into a private staging directory with <span class="font-mono">--no-checkout</span> and <span class="font-mono">GIT_LFS_SKIP_SMUDGE=1</span>, then runs inert repository inspection. Inert repositories check out automatically; repositories with hooks, checkout filters, or submodules pause for native confirmation — even inside Trusted Folders.
          </p>
          <div class="space-y-2.5 pt-1">
            <Checkbox
              label="Skip Git LFS smudge by default during checkout"
              description="Keeps GIT_LFS_SKIP_SMUDGE=1 enabled during Phase 2 checkout unless you opt in per clone."
              checked={$clonePolicyStore.skipLfsSmudgeDefault}
              testId="clone-policy-skip-lfs"
              onchange={(next) => clonePolicyStore.update({ skipLfsSmudgeDefault: next })}
            />
            <Checkbox
              label="Disable recursive submodules by default"
              description="Prevents automatic submodule initialization unless explicitly enabled in Clone Settings."
              checked={$clonePolicyStore.blockSubmodulesByDefault}
              testId="clone-policy-block-submodules"
              onchange={(next) => clonePolicyStore.update({ blockSubmodulesByDefault: next })}
            />
          </div>
        </section>
      </div>
    {/if}
  </main>
</div>
