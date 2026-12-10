<script lang="ts">
  import { onMount } from "svelte";
  import { KeyRound, Plus, Trash2, Check, Server } from "@lucide/svelte";
  import {
    loadGitLabSettings,
    saveGitLabHosts,
    saveGitLabToken,
    removeGitLabToken,
    type GitLabSettingsView,
  } from "../../forge/client";
  import { formatError } from "../../ui/formatError";

  let {
    suggestedHost = null,
    compact = false,
    onSaved,
  }: {
    suggestedHost?: string | null;
    compact?: boolean;
    onSaved?: () => void;
  } = $props();

  let settings = $state<GitLabSettingsView | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  let newHost = $state("");
  let tokenInputs = $state<Record<string, string>>({});

  $effect(() => {
    const candidate = suggestedHost?.trim().toLowerCase() ?? "";
    if (
      candidate &&
      candidate !== "gitlab.com" &&
      !newHost &&
      !settings?.hosts.some((h) => h.host === candidate)
    ) {
      newHost = candidate;
    }
  });

  async function refresh() {
    loading = true;
    error = null;
    try {
      settings = await loadGitLabSettings();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void refresh();
  });

  async function addHost() {
    const trimmed = newHost.trim();
    if (!trimmed || busy || !settings) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const existing = settings.hosts.filter((h) => !h.from_env).map((h) => h.host);
      settings = await saveGitLabHosts([...existing, trimmed]);
      newHost = "";
      notice = `Added GitLab host ${trimmed}.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function removeHost(host: string) {
    if (busy || !settings) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const remaining = settings.hosts
        .filter((h) => !h.from_env && h.host !== host)
        .map((h) => h.host);
      settings = await saveGitLabHosts(remaining);
      notice = `Removed GitLab host ${host}.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function saveToken(host: string) {
    const token = (tokenInputs[host] ?? "").trim();
    if (!token || busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      settings = await saveGitLabToken(host, token);
      tokenInputs = { ...tokenInputs, [host]: "" };
      notice = `Saved personal access token for ${host} in OS keychain.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function clearToken(host: string) {
    if (busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      settings = await removeGitLabToken(host);
      notice = `Removed stored token for ${host}.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div
  class="rounded-xl border border-edge bg-surface {compact ? 'p-3' : 'p-4'} space-y-3 text-xs"
  data-testid="gitlab-setup-card"
>
  <div class="flex items-start justify-between gap-2">
    <div class="space-y-0.5">
      <div class="flex items-center gap-1.5 font-medium text-textPrimary">
        <KeyRound size={13} class="text-accent shrink-0" />
        <span>GitLab Authentication &amp; Self-Hosted Domains</span>
      </div>
      <p class="text-meta text-textMuted">
        Personal access tokens are stored write-only in your OS keychain (never returned to the UI) and need <code class="font-mono">api</code> or <code class="font-mono">read_api</code> scope.
      </p>
    </div>
  </div>

  {#if loading && !settings}
    <div class="text-meta text-textMuted">Loading GitLab configuration…</div>
  {:else if settings}
    <div class="space-y-2.5">
      <!-- Default gitlab.com host -->
      <div class="rounded-lg border border-edge/70 bg-background/50 p-2.5 space-y-2">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0">
            <Server size={12} class="text-textMuted shrink-0" />
            <span class="font-mono text-textPrimary">gitlab.com</span>
            <span
              class="gp-chip"
              data-tone={settings.default_host_token_configured ? "ok" : "neutral"}
            >
              {settings.default_host_token_configured ? "Token configured" : "Not configured"}
            </span>
          </div>
          {#if settings.default_host_token_configured}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              onclick={() => void clearToken("gitlab.com")}
            >
              Remove token
            </button>
          {/if}
        </div>
        <form
          class="flex items-center gap-2"
          onsubmit={(e) => {
            e.preventDefault();
            void saveToken("gitlab.com");
          }}
        >
          <input
            type="password"
            autocomplete="off"
            spellcheck="false"
            class="gp-field flex-1 min-w-0 font-mono"
            data-size="sm"
            placeholder={settings.default_host_token_configured ? "Enter new token to replace stored token" : "glpat-…"}
            aria-label="Personal access token for gitlab.com"
            value={tokenInputs["gitlab.com"] ?? ""}
            oninput={(e) => {
              tokenInputs = { ...tokenInputs, "gitlab.com": e.currentTarget.value };
            }}
            disabled={busy}
          />
          <button
            type="submit"
            class="gp-btn shrink-0"
            data-variant="primary"
            data-size="sm"
            disabled={busy || !(tokenInputs["gitlab.com"] ?? "").trim()}
          >
            <span class="inline-flex items-center gap-1"><Check size={12} /> Save token</span>
          </button>
        </form>
      </div>

      <!-- Self-hosted GitLab domains -->
      {#each settings.hosts as entry (entry.host)}
        <div class="rounded-lg border border-edge/70 bg-background/50 p-2.5 space-y-2">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2 min-w-0">
              <Server size={12} class="text-textMuted shrink-0" />
              <span class="font-mono text-textPrimary truncate">{entry.host}</span>
              <span class="gp-chip" data-tone={entry.token_configured ? "ok" : "neutral"}>
                {entry.token_configured ? "Token configured" : "Not configured"}
              </span>
              {#if entry.from_env}
                <span class="gp-chip" data-tone="neutral" title="Configured via WAYLODE_GITLAB_HOSTS environment variable">
                  env
                </span>
              {/if}
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              {#if entry.token_configured}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void clearToken(entry.host)}
                >
                  Remove token
                </button>
              {/if}
              {#if !entry.from_env}
                <button
                  type="button"
                  class="gp-icon-btn"
                  title="Remove host {entry.host}"
                  aria-label="Remove host {entry.host}"
                  disabled={busy}
                  onclick={() => void removeHost(entry.host)}
                >
                  <Trash2 size={13} />
                </button>
              {/if}
            </div>
          </div>
          <form
            class="flex items-center gap-2"
            onsubmit={(e) => {
              e.preventDefault();
              void saveToken(entry.host);
            }}
          >
            <input
              type="password"
              autocomplete="off"
              spellcheck="false"
              class="gp-field flex-1 min-w-0 font-mono"
              data-size="sm"
              placeholder={entry.token_configured ? "Enter new token to replace stored token" : "glpat-…"}
              aria-label="Personal access token for {entry.host}"
              value={tokenInputs[entry.host] ?? ""}
              oninput={(e) => {
                tokenInputs = { ...tokenInputs, [entry.host]: e.currentTarget.value };
              }}
              disabled={busy}
            />
            <button
              type="submit"
              class="gp-btn shrink-0"
              data-variant="primary"
              data-size="sm"
              disabled={busy || !(tokenInputs[entry.host] ?? "").trim()}
            >
              <span class="inline-flex items-center gap-1"><Check size={12} /> Save token</span>
            </button>
          </form>
        </div>
      {/each}

      <!-- Add self-hosted GitLab domain -->
      <form
        class="flex items-center gap-2 pt-1"
        onsubmit={(e) => {
          e.preventDefault();
          void addHost();
        }}
      >
        <input
          type="text"
          class="gp-field flex-1 min-w-0 font-mono"
          data-size="sm"
          placeholder="Add self-hosted GitLab domain (e.g. git.corp.example)"
          aria-label="Self-hosted GitLab domain"
          bind:value={newHost}
          disabled={busy}
        />
        <button
          type="submit"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={busy || !newHost.trim()}
        >
          <span class="inline-flex items-center gap-1"><Plus size={12} /> Add host</span>
        </button>
      </form>
    </div>
  {/if}

  {#if notice}
    <div class="gp-notice" data-tone="ok" role="status">{notice}</div>
  {/if}
  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
  {/if}
</div>
