<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, KeyRound, LoaderCircle, RefreshCw, ShieldCheck, Trash2, X } from "@lucide/svelte";
  import {
    saveTaskSourceConfig,
    syncTaskSource,
    type ExternalTrackerKind,
    type SaveTaskSourceConfigInput,
    type SyncTaskSourceResponse,
    type TaskSourceListResponse,
    type TaskSourceStatus,
  } from "../../taskSource/client";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  const PROVIDERS: Array<{ kind: ExternalTrackerKind; label: string }> = [
    { kind: "github", label: "GitHub Issues" },
    { kind: "jira", label: "Jira" },
    { kind: "linear", label: "Linear" },
    { kind: "trello", label: "Trello" },
  ];

  let {
    isOpen = false,
    initialKind = "github",
    sources = [],
    repoPath = "",
    repositoryId = "",
    onClose,
    onSourcesUpdated,
    onSynced,
  }: {
    isOpen?: boolean;
    initialKind?: ExternalTrackerKind;
    sources?: TaskSourceStatus[];
    repoPath?: string;
    repositoryId?: string;
    onClose?: () => void;
    onSourcesUpdated?: (resp: TaskSourceListResponse) => void;
    onSynced?: (resp: SyncTaskSourceResponse) => void;
  } = $props();

  let selectedKind = $state<ExternalTrackerKind>("github");
  let enabled = $state(true);
  let consentAccepted = $state(false);
  let accountId = $state("");
  let baseUrl = $state("");
  let projectKey = $state("");
  let email = $state("");
  let teamKey = $state("");
  let boardId = $state("");
  let listFilter = $state("");
  let tokenInput = $state("");
  let fullResync = $state(false);

  let busy = $state(false);
  let syncing = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  const activeSource = $derived(
    sources.find((s) => s.kind === selectedKind) ?? null,
  );

  function availabilityLabel(avail: string | undefined): string {
    if (avail === "ready") return "Ready";
    if (avail === "disabled") return "Disabled";
    return "Needs setup";
  }

  function hydrateFromSource(kind: ExternalTrackerKind) {
    selectedKind = kind;
    const src = sources.find((s) => s.kind === kind);
    enabled = src ? src.enabled : true;
    consentAccepted = Boolean(src?.consent_at);
    accountId = src?.account_id ?? "";
    baseUrl = src?.base_url ?? "";
    projectKey = src?.project_key ?? "";
    email = src?.email ?? "";
    teamKey = src?.team_key ?? "";
    boardId = src?.board_id ?? "";
    listFilter = src?.list_filter ?? "";
    tokenInput = "";
    error = null;
    notice = null;
  }

  $effect(() => {
    if (isOpen) {
      hydrateFromSource(initialKind);
    }
  });

  function buildSavePayload(clearToken = false): SaveTaskSourceConfigInput {
    return {
      kind: selectedKind,
      enabled,
      consent_accepted: consentAccepted,
      account_id: accountId.trim() || null,
      base_url: baseUrl.trim() || null,
      project_key: projectKey.trim() || null,
      email: email.trim() || null,
      team_key: teamKey.trim() || null,
      board_id: boardId.trim() || null,
      list_filter: listFilter.trim() || null,
      token: !clearToken && tokenInput.trim() ? tokenInput.trim() : null,
      clear_token: clearToken,
    };
  }

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await saveTaskSourceConfig(buildSavePayload(false));
      tokenInput = "";
      onSourcesUpdated?.(updated);
      notice = `Saved ${selectedKind} configuration. API credentials are stored in OS Keychain only.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleClearToken() {
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await saveTaskSourceConfig(buildSavePayload(true));
      tokenInput = "";
      onSourcesUpdated?.(updated);
      notice = `Removed stored ${selectedKind} token from OS Keychain.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleSyncNow() {
    if (!repoPath && selectedKind === "github") {
      error = "Open a repository with a GitHub remote before syncing GitHub Issues.";
      return;
    }
    syncing = true;
    error = null;
    notice = null;
    try {
      const resp = await syncTaskSource({
        kind: selectedKind,
        repo_path: repoPath,
        repository_id: repositoryId,
        limit: 50,
        full_resync: fullResync,
      });
      onSynced?.(resp);
      notice = `Synced ${resp.fetched} item(s) (${resp.created} created, ${resp.updated} updated).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      syncing = false;
    }
  }
</script>

{#if isOpen}
  <div
    class="drawer-scrim gp-scrim bg-black/50 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="task-source-drawer-title"
      class="drawer-panel bg-surface shadow-float"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="task-source-drawer"
    >
      <header class="drawer-header">
        <div>
          <h2 id="task-source-drawer-title" class="text-sm font-semibold text-textPrimary">
            External Task Sources
          </h2>
          <p class="text-micro text-textMuted">
            Persistent local config &amp; incremental cursor sync · 100% BYOK
          </p>
        </div>
        <button type="button" class="gp-icon-btn" aria-label="Close drawer" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <div class="provider-tabs gp-segmented" role="group" aria-label="Select task source provider">
        {#each PROVIDERS as provider (provider.kind)}
          <button
            type="button"
            class="gp-seg-btn"
            aria-pressed={selectedKind === provider.kind}
            data-active={selectedKind === provider.kind}
            data-testid={`provider-tab-${provider.kind}`}
            onclick={() => hydrateFromSource(provider.kind)}
          >
            {provider.label}
          </button>
        {/each}
      </div>

      <div class="drawer-body">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

        <div class="status-card gp-card">
          <div class="status-row">
            <span class="gp-label">Status</span>
            <span
              class="gp-chip"
              data-tone={activeSource?.availability === "ready" ? "ok" : "neutral"}
              data-testid="source-availability-chip"
            >
              {availabilityLabel(activeSource?.availability)}
            </span>
          </div>
          {#if activeSource?.reason}
            <p class="text-micro text-textMuted">{activeSource.reason}</p>
          {/if}
          {#if activeSource?.last_cursor}
            <p class="text-micro text-textMuted font-mono truncate">
              Cursor: {activeSource.last_cursor}
            </p>
          {/if}
        </div>

        <form class="config-form" onsubmit={handleSave}>
          <label class="toggle-row">
            <Checkbox
              checked={enabled}
              onchange={() => (enabled = !enabled)}
              ariaLabel="Enable source"
            />
            <span class="text-meta text-textPrimary">Enable {selectedKind} sync on Task Board</span>
          </label>

          {#if selectedKind === "github"}
            <p class="text-micro text-textMuted">
              Uses your local <code>gh</code> CLI authentication and current repository remote. No extra API token is required.
            </p>
          {:else if selectedKind === "jira"}
            <label class="field-group">
              <span class="gp-label">Jira site URL (HTTPS)</span>
              <input
                type="url"
                class="gp-field"
                placeholder="https://your-site.atlassian.net"
                bind:value={baseUrl}
                required
                data-testid="jira-base-url-input"
              />
            </label>
            <label class="field-group">
              <span class="gp-label">Jira board key</span>
              <input
                type="text"
                class="gp-field"
                placeholder="ENG"
                bind:value={projectKey}
                required
                data-testid="jira-project-key-input"
              />
            </label>
            <label class="field-group">
              <span class="gp-label">Atlassian email (optional for Cloud Basic Auth)</span>
              <input
                type="email"
                class="gp-field"
                placeholder="you@company.com"
                bind:value={email}
                data-testid="jira-email-input"
              />
            </label>
          {:else if selectedKind === "linear"}
            <label class="field-group">
              <span class="gp-label">Linear team key (optional)</span>
              <input
                type="text"
                class="gp-field"
                placeholder="ENG"
                bind:value={teamKey}
                data-testid="linear-team-key-input"
              />
            </label>
          {:else if selectedKind === "trello"}
            <label class="field-group">
              <span class="gp-label">Trello board ID</span>
              <input
                type="text"
                class="gp-field"
                placeholder="Board ID from board URL"
                bind:value={boardId}
                required
                data-testid="trello-board-id-input"
              />
            </label>
            <label class="field-group">
              <span class="gp-label">List filter (optional)</span>
              <input
                type="text"
                class="gp-field"
                placeholder="e.g. To Do"
                bind:value={listFilter}
                data-testid="trello-list-filter-input"
              />
            </label>
          {/if}

          {#if selectedKind !== "github"}
            <div class="field-group">
              <div class="token-header">
                <span class="gp-label inline-flex items-center gap-1">
                  <KeyRound size={11} />
                  <span>
                    {selectedKind === "trello" ? "API credentials (key:token)" : "API token"}
                  </span>
                </span>
                {#if activeSource?.has_token}
                  <span class="gp-chip" data-tone="ok" data-testid="keychain-token-badge">
                    Stored in Keychain
                  </span>
                {/if}
              </div>
              <div class="token-row">
                <input
                  type="password"
                  autocomplete="off"
                  class="gp-field flex-1"
                  placeholder={activeSource?.has_token ? "Leave blank to keep stored token" : "Paste API token"}
                  bind:value={tokenInput}
                  data-testid="source-token-input"
                />
                {#if activeSource?.has_token}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    title="Remove token from OS Keychain"
                    aria-label="Remove token from OS Keychain"
                    disabled={busy}
                    onclick={() => void handleClearToken()}
                  >
                    <Trash2 size={12} />
                  </button>
                {/if}
              </div>
              <span class="text-micro text-textMuted inline-flex items-center gap-1">
                <ShieldCheck size={11} />
                <span>Saved directly to OS Keychain — never written to JSON or SQLite.</span>
              </span>
            </div>
          {/if}

          <label class="toggle-row">
            <Checkbox
              checked={consentAccepted}
              onchange={() => (consentAccepted = !consentAccepted)}
              ariaLabel="Consent to direct HTTPS sync"
            />
            <span class="text-micro text-textMuted">
              I consent to direct HTTPS requests from Waylode to {selectedKind} using my local credentials.
            </span>
          </label>

          <div class="form-actions">
            <button
              type="submit"
              class="gp-btn"
              data-variant="primary"
              disabled={busy}
              data-testid="source-save-btn"
            >
              {#if busy}<LoaderCircle size={12} class="animate-spin" />{:else}<Check size={12} />{/if}
              <span>Save configuration</span>
            </button>
          </div>
        </form>

        <div class="sync-footer gp-card">
          <label class="toggle-row">
            <Checkbox
              checked={fullResync}
              onchange={() => (fullResync = !fullResync)}
              ariaLabel="Ignore cursor and run full resync"
            />
            <span class="text-micro text-textMuted">Full resync (ignore incremental cursor)</span>
          </label>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            disabled={syncing || busy}
            data-testid="drawer-sync-now-btn"
            onclick={() => void handleSyncNow()}
          >
            <RefreshCw size={12} class={syncing ? "animate-spin" : ""} />
            <span>{syncing ? "Syncing…" : `Sync ${selectedKind} now`}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .drawer-scrim {
    position: fixed;
    inset: 0;
    display: flex;
    justify-content: flex-end;
  }
  .drawer-panel {
    width: min(440px, 96vw);
    height: 100%;
    display: flex;
    flex-direction: column;
    border-left: 1px solid rgb(var(--c-border));
    overflow: hidden;
  }
  .drawer-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    padding: 14px 16px;
    border-bottom: 1px solid rgb(var(--c-border) / 0.65);
  }
  .provider-tabs {
    margin: 10px 16px 0;
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
  .drawer-body {
    flex: 1;
    overflow-y: auto;
    padding: 14px 16px 20px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .status-card {
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    background: rgb(var(--c-bg) / 0.45);
  }
  .status-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .config-form {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .field-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .token-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .token-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .toggle-row {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    cursor: pointer;
  }
  .form-actions {
    display: flex;
    justify-content: flex-end;
    padding-top: 4px;
  }
  .sync-footer {
    margin-top: auto;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    background: rgb(var(--c-bg) / 0.45);
  }
</style>
