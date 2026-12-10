<script lang="ts">
  import { ChevronDown, ChevronRight, KeyRound, LoaderCircle, ShieldCheck, Trash2 } from "@lucide/svelte";
  import {
    deleteGitLabConnection,
    getGitLabConnectionStatus,
    saveGitLabConnection,
    type GitLabConnectionStatus,
  } from "../../forge/client";
  import { formatError } from "../../ui/formatError";

  let {
    initialHost = "gitlab.com",
    defaultExpanded = false,
    authWarning = null,
    onChanged,
  }: {
    initialHost?: string;
    defaultExpanded?: boolean;
    authWarning?: string | null;
    onChanged: (message: string) => void;
  } = $props();

  let expanded = $state(false);
  let hostInput = $state("gitlab.com");
  let tokenInput = $state("");
  let status = $state<GitLabConnectionStatus | null>(null);
  let loadingStatus = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let userToggled = $state(false);
  let userEditedHost = $state(false);

  $effect(() => {
    if (defaultExpanded && !userToggled) {
      expanded = true;
    }
  });

  $effect(() => {
    const nextHost = initialHost?.trim() || "gitlab.com";
    if (!userEditedHost) {
      hostInput = nextHost;
    }
  });

  async function refreshStatus(host?: string) {
    loadingStatus = true;
    try {
      status = await getGitLabConnectionStatus(host ?? (hostInput.trim() || "gitlab.com"));
    } catch {
      // Status probe is advisory; saving still validates host and token.
    } finally {
      loadingStatus = false;
    }
  }

  $effect(() => {
    const target = initialHost?.trim() || "gitlab.com";
    void refreshStatus(target);
  });

  const hasSavedToken = $derived(status?.has_keychain_token === true);
  const hasEnvToken = $derived(status?.has_env_token === true);
  const configuredHosts = $derived(status?.configured_hosts ?? []);
  const activeHost = $derived(status?.host ?? (hostInput.trim() || "gitlab.com"));

  function toggleExpanded() {
    userToggled = true;
    expanded = !expanded;
  }

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    const cleanHost = hostInput.trim();
    const cleanToken = tokenInput.trim();
    if (!cleanHost) {
      error = "Enter a GitLab hostname (e.g. gitlab.com or git.corp.example).";
      return;
    }
    busy = true;
    error = null;
    try {
      const next = await saveGitLabConnection({
        host: cleanHost,
        token: cleanToken || null,
        saveHost: cleanHost.toLowerCase() !== "gitlab.com",
      });
      status = next;
      hostInput = next.host;
      tokenInput = "";
      userEditedHost = false;
      const what = cleanToken
        ? `Saved GitLab token for ${next.host} to OS Keychain.`
        : `Saved self-hosted GitLab domain ${next.host}.`;
      onChanged(what);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleDelete(targetHost: string, removeHost: boolean) {
    busy = true;
    error = null;
    try {
      const next = await deleteGitLabConnection(targetHost, removeHost);
      status = next;
      const what = removeHost
        ? `Removed GitLab host and Keychain token for ${targetHost}.`
        : `Removed Keychain token for ${targetHost}.`;
      onChanged(what);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="gp-card p-3 space-y-2.5" data-testid="gitlab-connection-card">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <button
      type="button"
      class="flex min-w-0 items-center gap-2 text-left"
      aria-expanded={expanded}
      onclick={toggleExpanded}
      data-testid="gitlab-connection-toggle"
    >
      {#if expanded}
        <ChevronDown size={13} class="shrink-0 text-textMuted" />
      {:else}
        <ChevronRight size={13} class="shrink-0 text-textMuted" />
      {/if}
      <KeyRound size={13} class="shrink-0 text-accent" />
      <span class="font-medium text-textPrimary">GitLab Connection</span>
      <span class="font-mono text-meta text-textMuted truncate">{activeHost}</span>
    </button>

    <div class="flex items-center gap-1.5 shrink-0">
      {#if loadingStatus}
        <LoaderCircle size={12} class="animate-spin text-textMuted" />
      {:else if hasSavedToken}
        <span class="gp-chip" data-tone="ok" data-testid="gitlab-token-saved-chip">
          <ShieldCheck size={11} class="mr-1 inline" />Keychain token saved
        </span>
      {:else if hasEnvToken}
        <span class="gp-chip" data-tone="accent">GITLAB_TOKEN env</span>
      {:else}
        <span class="gp-chip" data-tone="warn" data-testid="gitlab-token-missing-chip">No token saved</span>
      {/if}
    </div>
  </div>

  {#if authWarning}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="gitlab-auth-warning">
      {authWarning}
    </div>
  {/if}

  {#if expanded}
    <form class="space-y-2.5 pt-1" onsubmit={handleSave} data-testid="gitlab-connection-form">
      {#if error}
        <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
      {/if}

      <div class="grid grid-cols-1 @xl:grid-cols-2 gap-2">
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">GitLab host (gitlab.com or self-hosted domain)</span>
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="gitlab.com or git.corp.example"
            aria-label="GitLab host"
            value={hostInput}
            oninput={(e) => {
              userEditedHost = true;
              hostInput = e.currentTarget.value;
            }}
            data-testid="gitlab-host-input"
          />
        </label>

        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Personal access token (write-only, stored in OS Keychain)</span>
          <input
            type="password"
            class="gp-field font-mono"
            placeholder={hasSavedToken ? "Enter new token to replace saved token" : "glpat-…"}
            aria-label="GitLab personal access token"
            autocomplete="off"
            bind:value={tokenInput}
            data-testid="gitlab-token-input"
          />
        </label>
      </div>

      {#if configuredHosts.length > 0}
        <div class="flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
          <span>Self-hosted domains:</span>
          {#each configuredHosts as host (host)}
            <span class="gp-chip inline-flex items-center gap-1 font-mono" data-tone="neutral">
              {host}
              <button
                type="button"
                class="hover:text-danger"
                aria-label={`Remove self-hosted GitLab host ${host}`}
                title={`Remove ${host}`}
                disabled={busy}
                onclick={() => void handleDelete(host, true)}
              >
                <Trash2 size={10} />
              </button>
            </span>
          {/each}
        </div>
      {/if}

      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="text-micro text-textMuted">
          Requires an API read token (or full API scope to post notes).
        </span>
        <div class="flex items-center gap-2">
          {#if hasSavedToken}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              onclick={() => void handleDelete(activeHost, false)}
              data-testid="gitlab-delete-token-btn"
            >
              Remove token
            </button>
          {/if}
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={busy || !hostInput.trim()}
            data-testid="gitlab-save-keychain-btn"
          >
            {#if busy}
              <LoaderCircle size={12} class="animate-spin" />
            {/if}
            <span>{tokenInput.trim() ? "Save to Keychain" : "Save host"}</span>
          </button>
        </div>
      </div>
    </form>
  {/if}
</div>
