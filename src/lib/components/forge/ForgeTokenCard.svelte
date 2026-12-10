<script lang="ts">
  import { KeyRound, LoaderCircle, Trash2 } from "@lucide/svelte";
  import {
    deleteForgeToken,
    forgeKindLabel,
    saveForgeToken,
    type ForgeRepoRef,
    type ForgeTokenStatus,
  } from "../../forge/client";
  import { formatError } from "../../ui/formatError";

  let {
    forge,
    status,
    authError = null,
    onSaved,
    onDeleted,
    onClose,
  }: {
    forge: ForgeRepoRef;
    status: ForgeTokenStatus | null;
    /** When present, renders as an authentication setup card explaining why credentials are needed. */
    authError?: string | null;
    onSaved: (nextStatus: ForgeTokenStatus) => void;
    onDeleted?: (nextStatus: ForgeTokenStatus) => void;
    onClose?: () => void;
  } = $props();

  let tokenInput = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);
  let savedFlash = $state(false);

  const label = $derived(forgeKindLabel(forge.kind));
  const isGitLab = $derived(forge.kind === "git_lab");
  const keychainSupported = $derived(status?.keychain_supported ?? true);
  const envHint = $derived(
    status?.env_var_hint ?? (isGitLab ? "GITLAB_TOKEN" : "BITBUCKET_TOKEN"),
  );
  const tokenLabel = $derived(
    isGitLab
      ? `GitLab personal access token (${forge.host})`
      : `Bitbucket access token or username:app_password (${forge.host})`,
  );
  const scopeGuidance = $derived(
    isGitLab
      ? "Recommended scope: api (read/write merge requests, diffs, notes, approvals, merges, issues, and pipelines)."
      : "Use a Repository/Workspace access token or username:app_password with pullrequests:write, issues:read, and pipelines:read.",
  );
  const placeholder = $derived(
    isGitLab ? "glpat-••••••••••••••••" : "username:app_password or token",
  );

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = tokenInput.trim();
    if (!trimmed || busy) return;
    busy = true;
    error = null;
    try {
      const next = await saveForgeToken(forge.kind, forge.host, trimmed);
      tokenInput = "";
      savedFlash = true;
      setTimeout(() => {
        savedFlash = false;
      }, 1500);
      onSaved(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleDelete() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      const next = await deleteForgeToken(forge.kind, forge.host);
      tokenInput = "";
      onDeleted?.(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div
  class="gp-card p-3 bg-surface/80 flex flex-col gap-2"
  data-testid="forge-token-card"
  role={authError ? "region" : undefined}
  aria-label="{label} authentication setup"
>
  <form class="flex flex-wrap items-center justify-between gap-2.5" onsubmit={handleSave}>
    <div class="flex items-center gap-2 min-w-0">
      <KeyRound size={14} class="text-textMuted shrink-0" />
      <span class="text-meta text-textPrimary font-medium truncate">{tokenLabel}</span>
      {#if status?.configured}
        <span class="gp-chip" data-tone="ok" data-testid="forge-token-source">
          {status.source === "keychain" ? "Keychain" : "Env"}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-2 flex-1 min-w-60 max-w-md justify-end">
      <input
        type="password"
        class="gp-field font-mono flex-1 min-w-0"
        {placeholder}
        aria-label="{label} token"
        autocomplete="off"
        spellcheck="false"
        bind:value={tokenInput}
        disabled={busy || !keychainSupported}
        data-testid="forge-token-input"
      />
      <button
        type="submit"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        disabled={busy || !keychainSupported || !tokenInput.trim()}
        data-testid="forge-token-save-btn"
      >
        {#if busy}
          <LoaderCircle size={12} class="animate-spin" />
        {/if}
        <span>{savedFlash ? "Saved" : "Save to Keychain"}</span>
      </button>
      {#if tokenInput.length > 0}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="ghost"
          data-size="sm"
          onclick={() => (tokenInput = "")}
          disabled={busy}
        >
          Clear
        </button>
      {:else if status?.configured && status.source === "keychain"}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="ghost"
          data-size="sm"
          onclick={() => void handleDelete()}
          disabled={busy}
          title="Remove stored token from OS Keychain"
          data-testid="forge-token-delete-btn"
        >
          <Trash2 size={12} />
          <span>Clear</span>
        </button>
      {:else if onClose && !authError}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="ghost"
          data-size="sm"
          onclick={onClose}
          disabled={busy}
        >
          Close
        </button>
      {/if}
    </div>
  </form>

  <div class="text-micro text-textMuted leading-relaxed">
    {scopeGuidance}
  </div>

  {#if authError}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="forge-auth-error">
      {authError}
    </div>
  {/if}

  {#if !keychainSupported}
    <div class="gp-notice text-meta" data-tone="unknown" role="status" data-testid="forge-keychain-fallback">
      OS Keychain storage is unavailable on this platform. Export <code class="font-mono">{envHint}</code> in your environment and restart Waylode.
    </div>
  {/if}

  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">
      {error}
    </div>
  {/if}
</div>
