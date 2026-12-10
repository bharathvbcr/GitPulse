<script lang="ts">
  import { Filter, History, RefreshCw, Settings } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import Toggle from "./Toggle.svelte";
  import {
    filterTurnCheckpoints,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    listTurnCheckpoints,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointList,
    type TurnCheckpointSettingsView,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    selectedTurnId?: string | null;
    refreshToken?: number;
    onSelectTurn?: (entry: TurnCheckpointSummary, previousTurnId: string | null) => void;
    onTurnsUpdated?: (entries: readonly TurnCheckpointSummary[]) => void;
  }

  let {
    repoPath,
    selectedTurnId = null,
    refreshToken = 0,
    onSelectTurn,
    onTurnsUpdated,
  }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let settings = $state<TurnCheckpointSettingsView | null>(null);
  let settingsLoading = $state(false);
  let settingsSaving = $state(false);
  let settingsError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let settingsGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const captureEnabled = $derived(settings?.effective_enabled ?? false);

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  async function refreshSettings() {
    if (!repoPath) {
      settings = null;
      return;
    }
    settingsGuard?.cancel();
    const guard = createAsyncGuard();
    settingsGuard = guard;
    settingsLoading = true;
    settingsError = null;
    try {
      const next = await getTurnCheckpointSettings(repoPath);
      if (guard.isLive()) settings = next;
    } catch (err) {
      if (guard.isLive()) settingsError = describeError(err, "settings");
    } finally {
      if (guard.isLive()) settingsLoading = false;
    }
  }

  async function toggleRepoCapture(next: boolean) {
    if (!repoPath || settingsSaving) return;
    settingsSaving = true;
    settingsError = null;
    try {
      settings = await saveTurnCheckpointSettings({
        repoPath,
        enabled: next,
      });
    } catch (err) {
      settingsError = describeError(err, "settings");
    } finally {
      settingsSaving = false;
    }
  }

  function openAgentSettings() {
    window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "agents" } }));
  }

  async function refresh() {
    if (!repoPath) {
      listData = null;
      return;
    }
    listGuard?.cancel();
    const guard = createAsyncGuard();
    listGuard = guard;
    loading = true;
    loadError = null;
    try {
      const next = await listTurnCheckpoints(repoPath, 60);
      if (guard.isLive()) {
        listData = next;
        onTurnsUpdated?.(next.entries);
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    onSelectTurn?.(entry, previousIdFor(entry.id));
  }

  $effect(() => {
    void repoPath;
    void refreshToken;
    void refresh();
    void refreshSettings();
    return () => {
      listGuard?.cancel();
      settingsGuard?.cancel();
    };
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta" data-testid="turn-checkpoints-panel">
  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else}
    <!-- Compact Bar: Capture Toggle + Settings Link + Filter Turns Input -->
    <div class="shrink-0 border-b border-edge/60 px-2.5 py-2 space-y-2" data-testid="turns-capture-bar">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-1.5 min-w-0">
          <span class="text-micro font-medium text-textPrimary truncate">Capture: This repo</span>
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            title="Host default and repository overrides in Settings → Agents"
            aria-label="Open Turn checkpoints in Settings"
            onclick={openAgentSettings}
          >
            <Settings size={11} />
          </button>
        </div>
        <Toggle
          checked={captureEnabled}
          disabled={settingsLoading || settingsSaving}
          ariaLabel="Capture: This repo"
          onchange={(next) => void toggleRepoCapture(next)}
        />
      </div>

      {#if settingsError}
        <div class="text-micro text-danger" role="alert">{settingsError}</div>
      {/if}

      <div class="flex items-center gap-1.5 rounded-full border border-edge bg-background px-2.5 py-1">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={query}
          type="text"
          placeholder="Filter turns…"
          aria-label="Filter turn checkpoints"
          class="flex-1 min-w-0 bg-transparent text-micro text-textPrimary outline-none placeholder:text-textMuted"
        />
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Refresh turn checkpoints"
          title="Refresh turn checkpoints"
          disabled={loading}
          onclick={() => void refresh()}
        >
          <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        </button>
      </div>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-1.5" data-testid="agent-turns-list">
      {#if loading && !listData}
        <div class="p-2 text-micro text-textMuted">Loading turn checkpoints…</div>
      {:else if loadError}
        <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
          <div>{loadError}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
        </div>
      {:else if filtered.length === 0}
        <div class="flex flex-col items-center justify-center gap-2 p-4 text-center text-micro text-textMuted">
          <History size={16} />
          {#if listData?.entries.length}
            <span>No turns match filter.</span>
          {:else if settings && !captureEnabled}
            <span class="font-medium text-textPrimary">Turn checkpoints are off for this repository.</span>
            <span class="leading-snug">
              Enable capture to snapshot worktree state at each agent turn boundary under <code>refs/gitpulse/turns/</code>.
            </span>
            <button
              type="button"
              class="gp-btn mt-1"
              data-variant="primary"
              data-size="sm"
              disabled={settingsSaving}
              data-testid="enable-turn-checkpoints-repo"
              onclick={() => void toggleRepoCapture(true)}
            >
              Enable for this repository
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-variant="ghost"
              data-size="sm"
              onclick={openAgentSettings}
            >
              Manage host default in Settings
            </button>
          {:else}
            <span>No turn checkpoints recorded yet.</span>
            <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
          {/if}
        </div>
      {:else}
        {#each filtered as entry (entry.id)}
          {@const omitted = totalOmittedFiles(entry.omissions)}
          {@const isSelected = selectedTurnId === entry.id}
          <button
            type="button"
            aria-pressed={isSelected}
            data-selected={isSelected ? "true" : "false"}
            data-testid="turn-checkpoint-card"
            class="w-full rounded-lg border px-2.5 py-2 text-left transition-colors space-y-1 {isSelected
              ? 'border-accent bg-accent/10 shadow-2xs'
              : 'border-edge/70 bg-background/70 hover:border-accent/55 hover:bg-surfaceHover/60'}"
            onclick={() => selectTurn(entry)}
          >
            <div class="flex items-start justify-between gap-2">
              <span class="text-micro leading-snug line-clamp-2 {isSelected ? 'font-semibold text-textPrimary' : 'font-medium text-textPrimary'}">
                {entry.label || entry.id}
              </span>
              <span class="shrink-0 font-mono text-micro text-textMuted">{formatRelativeTurnTime(entry.created_at)}</span>
            </div>
            <div class="flex items-center justify-between gap-1.5 text-micro font-mono text-textMuted">
              <span class="truncate">
                {entry.files} {entry.files === 1 ? "file" : "files"}{entry.branch ? ` · ${entry.branch}` : ""}
              </span>
              <span class="shrink-0 flex items-center gap-1.5" title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}>
                {#if omitted > 0}
                  <span class="text-warn" title="{omitted} omitted files">!{omitted}</span>
                {/if}
                {#if !entry.stats_complete}~{/if}<span class="text-ok">+{entry.additions}</span>
                <span class="text-danger">−{entry.deletions}</span>
              </span>
            </div>
          </button>
        {/each}
        {#if listData?.truncated}
          <div class="px-2 py-1 text-micro text-textMuted">
            Showing {listData.entries.length} of {listData.total} checkpoints.
          </div>
        {/if}
      {/if}
    </div>
  {/if}
</div>
