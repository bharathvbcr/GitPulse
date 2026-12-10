<script lang="ts">
  import {
    AlertTriangle,
    ArrowLeft,
    Check,
    EyeOff,
    Filter,
    History,
    RefreshCw,
    RotateCcw,
    Settings,
    ShieldAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    canApplyTurnCheckpointRewind,
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatCheckpointScopeLabel,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    previewTurnCheckpointRestore,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointRestorePreview,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import {
    refreshTurnCheckpointSettings,
    turnCheckpointSettingsStore,
    updateTurnCheckpointSettings,
  } from "../stores/turnCheckpointSettingsStore";

  export interface TurnCheckpointRestoredEvent {
    checkpoint: TurnCheckpointSummary;
    restore: TurnCheckpointRestore;
    restoredFiles: number;
  }

  interface Props {
    repoPath: string | null;
    onRestored?: (event: TurnCheckpointRestoredEvent) => void;
  }

  let { repoPath, onRestored }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  // Per-repo status popover state
  let popoverOpen = $state(false);
  let settingsError = $state<string | null>(null);

  // Inline Rewind preview drawer state
  let previewTarget = $state<TurnCheckpointSummary | null>(null);
  let previewData = $state<TurnCheckpointRestorePreview | null>(null);
  let previewLoading = $state(false);
  let previewError = $state<string | null>(null);
  let overwriteConfirmed = $state(false);
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let previewGuard: AsyncGuard | null = null;

  const settingsState = $derived($turnCheckpointSettingsStore);
  const settingsView = $derived(
    settingsState.repoPath === repoPath ? settingsState.view : null,
  );
  const settingsBusy = $derived(settingsState.loading || settingsState.saving);
  const statusLabel = $derived(formatCheckpointScopeLabel(settingsView));
  const checkpointsActive = $derived(settingsView?.effective_enabled ?? false);

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const applyAllowed = $derived(
    canApplyTurnCheckpointRewind(previewData, overwriteConfirmed, restoring),
  );

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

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
        if (selected && !next.entries.some((entry) => entry.id === selected?.id)) {
          selected = null;
          diffData = null;
        }
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function loadDiffForSelected(comparePrev: boolean) {
    if (!repoPath || !selected) return;
    const prevId = previousIdFor(selected.id);
    const against = comparePrev ? prevId : null;
    if (against === null && selected.parent === null) {
      diffLoading = false;
      diffData = null;
      diffError = null;
      return;
    }
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await diffTurnCheckpoint(repoPath, selected.id, against);
      if (guard.isLive()) diffData = next;
    } catch (err) {
      if (guard.isLive()) diffError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    if (!hasPrev && entry.parent === null) {
      diffLoading = false;
      return;
    }
    void loadDiffForSelected(hasPrev);
  }

  function backToList() {
    diffGuard?.cancel();
    selected = null;
    diffData = null;
    diffError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function closeRewindPreview() {
    previewGuard?.cancel();
    previewTarget = null;
    previewData = null;
    previewLoading = false;
    previewError = null;
    overwriteConfirmed = false;
    restoreError = null;
  }

  async function openRewindPreview(entry: TurnCheckpointSummary) {
    if (!repoPath) return;
    if (previewTarget?.id === entry.id && !previewError) {
      closeRewindPreview();
      return;
    }
    previewGuard?.cancel();
    const guard = createAsyncGuard();
    previewGuard = guard;
    previewTarget = entry;
    previewData = null;
    previewLoading = true;
    previewError = null;
    overwriteConfirmed = false;
    restoreError = null;
    try {
      const next = await previewTurnCheckpointRestore(repoPath, entry.ref_name);
      if (guard.isLive()) {
        previewData = next;
      }
    } catch (err) {
      if (guard.isLive()) {
        previewError = describeError(err, "diff");
      }
    } finally {
      if (guard.isLive()) {
        previewLoading = false;
      }
    }
  }

  async function applyRewind() {
    if (!repoPath || !previewTarget || !previewData || !applyAllowed) return;
    restoring = true;
    restoreError = null;
    const target = previewTarget;
    const preview = previewData;
    try {
      const restored = await restoreTurnCheckpoint(repoPath, target.ref_name, {
        force: preview.dirty ? overwriteConfirmed : false,
      });
      closeRewindPreview();
      onRestored?.({
        checkpoint: target,
        restore: restored,
        restoredFiles: preview.tracked_revert_count,
      });
      void refresh();
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      restoring = false;
    }
  }

  async function saveRepoOverride(repoEnabled: boolean | null) {
    if (!repoPath || settingsBusy) return;
    settingsError = null;
    try {
      if (repoEnabled === null) {
        await updateTurnCheckpointSettings({ repoPath, clearRepoOverride: true });
      } else {
        await updateTurnCheckpointSettings({ repoPath, repoEnabled });
      }
      popoverOpen = false;
    } catch (err) {
      settingsError = describeError(err, "history");
    }
  }

  async function toggleGlobalDefault() {
    if (settingsBusy) return;
    settingsError = null;
    const next = !(settingsView?.global_enabled ?? false);
    try {
      await updateTurnCheckpointSettings({ repoPath, globalEnabled: next });
      popoverOpen = false;
    } catch (err) {
      settingsError = describeError(err, "history");
    }
  }

  function formatOverwrittenPaths(paths: readonly string[], total: number): string {
    if (paths.length === 0) return "";
    const shown = paths.slice(0, 3).join(", ");
    const remaining = total - Math.min(paths.length, 3);
    return remaining > 0 ? `${shown} +${remaining} more` : shown;
  }

  $effect(() => {
    void repoPath;
    backToList();
    closeRewindPreview();
    popoverOpen = false;
    settingsError = null;
    listData = null;
    void refresh();
    if (repoPath) {
      void refreshTurnCheckpointSettings(repoPath).catch(() => {});
    }
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
      previewGuard?.cancel();
    };
  });

  $effect(() => {
    if (!selected && !previewTarget && !popoverOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (popoverOpen) {
          popoverOpen = false;
        } else if (previewTarget) {
          closeRewindPreview();
        } else if (selected) {
          backToList();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
</script>

{#snippet rewindPreviewDrawer(entry: TurnCheckpointSummary)}
  <div
    class="border-t border-border/70 bg-background/80 p-2 space-y-2 text-micro"
    data-testid="rewind-preview-drawer"
  >
    <div class="flex items-center justify-between gap-1.5">
      <span class="font-semibold uppercase tracking-wider text-text">Rewind preview</span>
      <span class="font-mono text-textMuted shrink-0">#{shortHash(entry.commit)}</span>
    </div>

    {#if previewLoading}
      <div class="py-1 text-textMuted">Computing rewind impact…</div>
    {:else if previewError}
      <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
        <div class="break-words">{previewError}</div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => void openRewindPreview(entry)}
        >
          Try again
        </button>
      </div>
    {:else if previewData}
      {@const previewOmitted = totalOmittedFiles(previewData.omissions)}
      {@const omissionNotes = formatOmissionSummary(previewData.omissions)}
      <div class="rounded border border-border/80 bg-surface/60 divide-y divide-border/50 overflow-hidden">
        <div class="px-2 py-1.5 flex items-start gap-1.5">
          <History size={12} class="text-accent shrink-0 mt-0.5" />
          <div class="min-w-0">
            <div class="text-text" data-testid="rewind-preview-tracked-count">
              {#if previewData.tracked_revert_count === 0}
                No tracked files differ from this checkpoint
              {:else}
                {previewData.tracked_revert_count} tracked {previewData.tracked_revert_count === 1 ? "file" : "files"} will revert
              {/if}
            </div>
            {#if previewData.tracked_to_revert.length > 0}
              <div class="font-mono text-textMuted truncate">
                {formatOverwrittenPaths(
                  previewData.tracked_to_revert.map((f) => f.path),
                  previewData.tracked_revert_count,
                )}
              </div>
            {/if}
          </div>
        </div>

        {#if previewData.dirty || previewData.overwritten_count > 0}
          <div class="px-2 py-1.5 bg-warn/10 flex items-start gap-1.5" data-testid="rewind-preview-dirty-warning">
            <AlertTriangle size={12} class="text-warn shrink-0 mt-0.5" />
            <div class="min-w-0">
              <div class="text-warn font-medium">
                {#if previewData.overwritten_count > 0}
                  {previewData.overwritten_count} uncommitted {previewData.overwritten_count === 1 ? "file" : "files"} will be overwritten
                {:else}
                  Working tree has uncommitted changes
                {/if}
              </div>
              {#if previewData.overwritten_files.length > 0}
                <div class="font-mono text-textMuted mt-0.5 truncate">
                  {formatOverwrittenPaths(previewData.overwritten_files, previewData.overwritten_count)}
                </div>
              {/if}
            </div>
          </div>
        {/if}

        {#if previewOmitted > 0 || previewData.omissions.wholesale}
          <div class="px-2 py-1.5 flex items-start gap-1.5" data-testid="rewind-preview-omissions">
            <EyeOff size={12} class="text-textMuted shrink-0 mt-0.5" />
            <div class="min-w-0 text-textMuted space-y-0.5">
              {#each omissionNotes as note (note)}
                <div class="break-words">{note}</div>
              {/each}
            </div>
          </div>
        {/if}

        {#if previewData.parked_op}
          <div class="px-2 py-1.5 bg-danger/10 flex items-start gap-1.5 text-danger" role="alert">
            <ShieldAlert size={12} class="shrink-0 mt-0.5" />
            <div class="min-w-0 break-words">
              Cannot rewind while a {previewData.parked_op} is in progress.
            </div>
          </div>
        {/if}
      </div>

      {#if restoreError}
        <div class="gp-notice break-words" data-tone="danger" role="alert">{restoreError}</div>
      {/if}

      <div class="pt-0.5 space-y-2">
        {#if previewData.dirty}
          <label class="flex items-start gap-1.5 cursor-pointer select-none">
            <input
              type="checkbox"
              class="mt-0.5 shrink-0 accent-accent"
              bind:checked={overwriteConfirmed}
              disabled={restoring}
              data-testid="rewind-overwrite-checkbox"
            />
            <span class="text-text leading-snug">Overwrite uncommitted changes</span>
          </label>
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-1.5">
          <button
            type="button"
            class="gp-btn text-micro!"
            data-size="sm"
            disabled={restoring}
            onclick={closeRewindPreview}
            data-testid="rewind-cancel-btn"
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn text-micro!"
            data-variant="primary"
            data-size="sm"
            disabled={!applyAllowed}
            onclick={() => void applyRewind()}
            data-testid="rewind-apply-btn"
          >
            {restoring ? "Rewinding…" : "Apply rewind"}
          </button>
        </div>
      </div>
    {/if}
  </div>
{/snippet}

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta">
  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else}
    <!-- Compact per-repo Checkpoints status bar & quick-toggle popover -->
    <div
      class="relative shrink-0 flex items-center justify-between gap-1.5 px-2.5 py-1.5 border-b border-border/60 bg-background/40"
      data-testid="turn-checkpoints-status-bar"
    >
      <button
        type="button"
        class="flex items-center gap-1.5 min-w-0 text-left hover:text-text transition-colors"
        aria-expanded={popoverOpen}
        aria-haspopup="menu"
        onclick={() => (popoverOpen = !popoverOpen)}
        data-testid="turn-checkpoints-status-pill"
      >
        <span
          class="w-1.5 h-1.5 rounded-full shrink-0 {checkpointsActive ? 'bg-ok' : 'bg-textMuted/50'}"
          aria-hidden="true"
        ></span>
        <span class="text-micro font-medium text-textMuted truncate">{statusLabel}</span>
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Configure turn checkpoints"
        title="Checkpoint scope"
        aria-expanded={popoverOpen}
        onclick={() => (popoverOpen = !popoverOpen)}
        data-testid="turn-checkpoints-scope-btn"
      >
        <Settings size={11} />
      </button>

      {#if popoverOpen}
        <div
          class="absolute right-1.5 left-1.5 top-full mt-1 z-30 rounded-md border border-border bg-surface p-1.5 shadow-lg space-y-1 text-micro"
          role="menu"
          aria-label="Turn checkpoint scope"
          data-testid="turn-checkpoints-popover"
        >
          <div class="px-1.5 py-0.5 font-medium text-textMuted">This repository</div>
          <button
            type="button"
            role="menuitemradio"
            aria-checked={settingsView?.repo_override === true}
            disabled={settingsBusy}
            class="w-full flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-background/70 text-text text-left"
            onclick={() => void saveRepoOverride(true)}
            data-testid="turn-checkpoints-repo-on"
          >
            <span>On (This repo)</span>
            {#if settingsView?.repo_override === true}
              <Check size={12} class="text-accent shrink-0" />
            {/if}
          </button>
          <button
            type="button"
            role="menuitemradio"
            aria-checked={settingsView?.repo_override === false}
            disabled={settingsBusy}
            class="w-full flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-background/70 text-text text-left"
            onclick={() => void saveRepoOverride(false)}
            data-testid="turn-checkpoints-repo-off"
          >
            <span>Off (This repo)</span>
            {#if settingsView?.repo_override === false}
              <Check size={12} class="text-accent shrink-0" />
            {/if}
          </button>
          <button
            type="button"
            role="menuitemradio"
            aria-checked={settingsView?.repo_override === null}
            disabled={settingsBusy}
            class="w-full flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-background/70 text-textMuted hover:text-text text-left"
            onclick={() => void saveRepoOverride(null)}
            data-testid="turn-checkpoints-repo-inherit"
          >
            <span>Use global default ({settingsView?.global_enabled ? "On" : "Off"})</span>
            {#if settingsView?.repo_override === null}
              <Check size={12} class="text-accent shrink-0" />
            {/if}
          </button>
          <div class="border-t border-border/60 pt-1">
            <button
              type="button"
              role="menuitemcheckbox"
              aria-checked={settingsView?.global_enabled ?? false}
              disabled={settingsBusy}
              class="w-full flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-background/70 text-text text-left"
              onclick={() => void toggleGlobalDefault()}
              data-testid="turn-checkpoints-global-toggle"
            >
              <span>Global default: {settingsView?.global_enabled ? "On" : "Off"}</span>
              <span class="text-accent">Toggle</span>
            </button>
          </div>
          {#if settingsError}
            <div class="gp-notice" data-tone="danger" role="alert">{settingsError}</div>
          {/if}
        </div>
      {/if}
    </div>

    {#if selected}
      <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5">
        <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
          <ArrowLeft size={11} />
          <span>Turns</span>
        </button>
        <div class="flex items-center gap-1.5 min-w-0">
          <span class="font-mono text-micro text-textMuted truncate">
            {#if diffData}
              {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
            {:else}
              {shortHash(selected.commit)}
            {/if}
          </span>
          <button
            type="button"
            class="gp-btn text-micro! shrink-0"
            data-size="sm"
            onclick={() => selected && void openRewindPreview(selected)}
            data-testid="turn-detail-rewind-btn"
          >
            <RotateCcw size={11} />
            <span>Rewind</span>
          </button>
        </div>
      </div>

      <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
        <div class="space-y-1">
          <div class="font-medium text-text break-words">{selected.label || selected.id}</div>
          <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-micro font-mono text-textMuted">
            <span>{formatRelativeTurnTime(selected.created_at)}</span>
            {#if selected.branch}<span>{selected.branch}</span>{/if}
            {#if selected.event}<span>{selected.event}</span>{/if}
            {#if selected.session_id}
              <span class="gp-chip" data-tone="neutral" title="Session {selected.session_id}">
                {selected.session_id.slice(0, 8)}
              </span>
            {/if}
            <span title={selected.stats_complete ? undefined : "Stats truncated at capture limit"}>
              {#if !selected.stats_complete}~{/if}<span class="text-ok">+{selected.additions}</span>
              <span class="text-danger">−{selected.deletions}</span>
            </span>
          </div>
        </div>

        {#if previewTarget?.id === selected.id}
          <div class="rounded border border-accent/45 overflow-hidden">
            {@render rewindPreviewDrawer(selected)}
          </div>
        {/if}

        {#if previousTurnId && selected.parent !== null}
          <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Diff base">
            <button
              type="button"
              class="gp-seg-btn px-1.5! text-micro"
              aria-pressed={againstPrevious}
              data-active={againstPrevious ? "true" : "false"}
              onclick={() => setCompareMode(true)}
            >
              Previous turn
            </button>
            <button
              type="button"
              class="gp-seg-btn px-1.5! text-micro"
              aria-pressed={!againstPrevious}
              data-active={!againstPrevious ? "true" : "false"}
              onclick={() => setCompareMode(false)}
            >
              Since HEAD
            </button>
          </div>
        {/if}

        {#if totalOmittedFiles(selected.omissions) > 0 || selected.omissions.wholesale}
          <div class="rounded border border-warn/35 bg-warn/10 px-2 py-1.5 text-micro space-y-0.5">
            <div class="flex items-center gap-1 font-medium text-text">
              <ShieldAlert size={12} class="text-warn shrink-0" />
              <span>Checkpoint omissions</span>
            </div>
            {#each formatOmissionSummary(selected.omissions) as note (note)}
              <div class="text-textMuted">{note}</div>
            {/each}
          </div>
        {/if}

        {#if !previousTurnId && selected.parent === null}
          <div class="rounded border border-border px-2.5 py-2 text-micro text-textMuted">
            Initial checkpoint has no parent commit or earlier turn to diff against.
          </div>
        {:else if diffLoading}
          <div class="py-3 text-micro text-textMuted">Loading turn diff…</div>
        {:else if diffError}
          <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
            <div>{diffError}</div>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadDiffForSelected(againstPrevious)}>
              Try again
            </button>
          </div>
        {:else if diffData}
          <UnifiedPatchView
            patch={diffData.patch}
            truncated={diffData.truncated}
            redacted={diffData.redacted}
            defaultExpandLimit={4}
            emptyMessage="No textual diff recorded for this turn."
          />
        {/if}
      </div>
    {:else}
      <div class="shrink-0 flex items-center gap-1 px-2 py-1.5">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={query}
          type="text"
          placeholder="Filter turns…"
          aria-label="Filter turn checkpoints"
          class="flex-1 min-w-0 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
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

      <div class="flex-1 min-h-0 overflow-y-auto p-1.5 space-y-1.5">
        {#if loading && !listData}
          <div class="p-2 text-micro text-textMuted">Loading turn checkpoints…</div>
        {:else if loadError}
          <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
            <div>{loadError}</div>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
          </div>
        {:else if filtered.length === 0}
          <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
            <History size={16} />
            <span>{listData?.entries.length ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
            <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
          </div>
        {:else}
          {#each filtered as entry (entry.id)}
            {@const omitted = totalOmittedFiles(entry.omissions)}
            {@const isPreviewing = previewTarget?.id === entry.id}
            <div
              class="rounded border overflow-hidden transition-colors {isPreviewing
                ? 'border-accent/60 bg-surface/80'
                : 'border-border/65 bg-background/60 hover:border-accent/55'}"
            >
              <div class="px-2 py-1.5 space-y-1 {isPreviewing ? 'border-l-2 border-l-accent' : ''}">
                <div class="flex items-start justify-between gap-1.5">
                  <button
                    type="button"
                    class="flex-1 min-w-0 text-left text-micro font-medium text-text line-clamp-2 hover:text-accent transition-colors"
                    onclick={() => selectTurn(entry)}
                  >
                    {entry.label || entry.id}
                  </button>
                  <button
                    type="button"
                    class="gp-btn text-micro! px-1.5! py-0.5! shrink-0"
                    data-size="sm"
                    aria-expanded={isPreviewing}
                    onclick={() => void openRewindPreview(entry)}
                    data-testid="turn-rewind-btn-{entry.id}"
                  >
                    <RotateCcw size={10} />
                    <span>Rewind</span>
                  </button>
                </div>
                <div class="flex items-center justify-between gap-1.5 text-micro font-mono text-textMuted">
                  <span class="truncate">
                    {formatRelativeTurnTime(entry.created_at)}{entry.branch ? ` · ${entry.branch}` : ""}
                  </span>
                  <span class="shrink-0 flex items-center gap-1" title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}>
                    {#if omitted > 0}
                      <span class="text-warn" title="{omitted} omitted files">!{omitted}</span>
                    {/if}
                    {#if !entry.stats_complete}~{/if}<span class="text-ok">+{entry.additions}</span>
                    <span class="text-danger">−{entry.deletions}</span>
                  </span>
                </div>
              </div>
              {#if isPreviewing}
                {@render rewindPreviewDrawer(entry)}
              {/if}
            </div>
          {/each}
          {#if listData?.truncated}
            <div class="px-2 py-1 text-micro text-textMuted">
              Showing {listData.entries.length} of {listData.total} checkpoints.
            </div>
          {/if}
        {/if}
      </div>
    {/if}
  {/if}
</div>
