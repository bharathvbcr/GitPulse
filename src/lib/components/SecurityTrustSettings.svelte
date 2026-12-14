<script lang="ts">
  import { ShieldCheck, ShieldOff, RefreshCw } from "@lucide/svelte";
  import {
    readGitCredentialHelperStatus,
    type GitCredentialHelperStatus,
  } from "../repos/securityReadiness";
  import {
    listTrustedRepositories,
    revokeTrustedRepository,
    type TrustedRepositoryEntry,
  } from "../desktop/permissions";
  import { askConfirm } from "../stores/modalStore";
  import { formatError } from "../ui/formatError";

  let {
    mode = "trust",
    active = false,
  }: {
    mode?: "trust" | "clone";
    active?: boolean;
  } = $props();

  let trustedRepos = $state<TrustedRepositoryEntry[]>([]);
  let trustLoading = $state(false);
  let trustError = $state<string | null>(null);
  let revokingPath = $state<string | null>(null);

  let credHelper = $state<GitCredentialHelperStatus | null>(null);
  let credLoading = $state(false);
  let credError = $state<string | null>(null);

  async function refreshTrustStatus() {
    trustLoading = true;
    try {
      trustedRepos = await listTrustedRepositories();
      trustError = null;
    } catch (err) {
      trustError = formatError(err);
    } finally {
      trustLoading = false;
    }
  }

  async function refreshCredentialHelper() {
    credLoading = true;
    try {
      credHelper = await readGitCredentialHelperStatus();
      credError = null;
    } catch (err) {
      credError = formatError(err);
    } finally {
      credLoading = false;
    }
  }

  async function revokeRepo(entry: TrustedRepositoryEntry) {
    if (revokingPath) return;
    const confirmed = await askConfirm({
      title: "Revoke repository trust?",
      message: `Waylode will ask before running hooks, scripts, or agents in ${entry.path} until you trust it again.`,
      confirmLabel: "Revoke",
      destructive: true,
    });
    if (!confirmed) return;
    revokingPath = entry.path;
    try {
      await revokeTrustedRepository(entry.path);
      await refreshTrustStatus();
    } catch (err) {
      trustError = formatError(err);
    } finally {
      revokingPath = null;
    }
  }

  $effect(() => {
    if (!active) return;
    if (mode === "trust") {
      void refreshTrustStatus();
    } else {
      void refreshCredentialHelper();
    }
  });
</script>

{#if mode === "trust"}
  <div class="flex flex-col gap-2.5">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <ShieldCheck size={14} class="text-accent shrink-0" />
        <h3 class="gp-label">Local repository trust status</h3>
      </div>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={trustLoading}
        onclick={() => void refreshTrustStatus()}
      >
        <RefreshCw size={11} />
        {trustLoading ? "Refreshing…" : "Refresh"}
      </button>
    </div>
    <p class="text-micro text-textMuted">
      Repositories explicitly approved on this machine. Revoking trust records an ask-before-trust
      marker so even a Trusted Folder will prompt before running code.
    </p>
    {#if trustError}
      <p class="text-micro text-danger" role="alert">{trustError}</p>
    {:else if trustLoading && trustedRepos.length === 0}
      <p class="text-micro text-textMuted" role="status">Reading trusted repositories…</p>
    {:else if trustedRepos.length === 0}
      <p class="text-micro text-textMuted" data-testid="security-trusted-repos-empty">
        No individually trusted repositories recorded yet.
      </p>
    {:else}
      <ul class="flex flex-col gap-1.5" data-testid="security-trusted-repos-list">
        {#each trustedRepos as entry (entry.path)}
          <li class="flex items-center justify-between gap-2 rounded-lg bg-surfaceHover/40 px-2.5 py-1.5">
            <div class="min-w-0 flex-1">
              <div class="font-mono text-micro text-textPrimary truncate" title={entry.path}>{entry.path}</div>
              <div class="text-micro text-textMuted">{entry.scope === "repository" ? "Repository & worktrees" : "Checkout only"}</div>
            </div>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1 shrink-0"
              data-size="sm"
              disabled={revokingPath === entry.path}
              onclick={() => void revokeRepo(entry)}
            >
              <ShieldOff size={11} />
              {revokingPath === entry.path ? "Revoking…" : "Revoke"}
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </div>
{:else}
  <div class="flex flex-col gap-2.5">
    <h3 class="gp-label">Safe clone defaults &amp; credential helper</h3>
    <div class="flex flex-wrap gap-2">
      <span class="gp-chip text-micro" data-tone="ok" data-kind="label" data-testid="security-safe-clone-lfs">
        LFS smudge skipped by default (GIT_LFS_SKIP_SMUDGE=1)
      </span>
      <span class="gp-chip text-micro" data-tone="ok" data-kind="label" data-testid="security-safe-clone-quarantine">
        Cloned repositories quarantined (ask before trust)
      </span>
    </div>
    <p class="text-micro text-textMuted">
      Repositories cloned through GitPulse skip Git LFS smudge filters by default and record an
      ask-before-trust quarantine entry so they require explicit trust confirmation even when cloned into a Trusted Folder.
    </p>
    <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 flex items-center justify-between gap-2" data-testid="security-credential-helper-status">
      <div class="min-w-0">
        <div class="text-meta font-medium text-textPrimary">Git credential helper</div>
        {#if credError}
          <div class="text-micro text-warn">{credError}</div>
        {:else if credHelper}
          <div class="text-micro text-textMuted">{credHelper.detail}</div>
        {:else}
          <div class="text-micro text-textMuted">Checking local Git credential helper…</div>
        {/if}
      </div>
      <span
        class="gp-chip text-micro shrink-0"
        data-tone={credHelper?.configured ? "ok" : "warn"}
        data-kind="label"
      >
        {credHelper?.configured ? "Configured" : "Not configured"}
      </span>
    </div>
  </div>
{/if}
