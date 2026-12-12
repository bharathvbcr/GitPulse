<script lang="ts">
  import {
    ArrowLeft,
    Check,
    ChevronDown,
    ChevronRight,
    ExternalLink,
    EyeOff,
    Funnel,
    Maximize2,
    RotateCcwClock,
    RefreshCw,
    RotateCcw,
    Settings,
    ShieldAlert,
    TriangleAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { invoke } from "../ipc/invoke";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { askConfirm } from "../stores/modalStore";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import Checkbox from "./Checkbox.svelte";
  import { LAYERS } from "../ui/layers";
  import {
    canApplyTurnCheckpointRewind,
    diffTurnCheckpointFile,
    executeTurnCheckpointRestore,
    filterTurnCheckpoints,
    formatCheckpointScopeLabel,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    listTurnCheckpointFiles,
    listTurnCheckpoints,
    previewTurnCheckpointRestore,
    restoreTurnCheckpoint,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointFileEntry,
    type TurnCheckpointFileList,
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
    onOpenTimeline?: (turnId?: string) => void;
    onRestored?: (event: TurnCheckpointRestoredEvent) => void;
    onCompare?: (base: string, target: string) => void;
  }

  let { repoPath, onOpenTimeline, onRestored, onCompare }: Props = $props();

  const PAGE_SIZE = 50;

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadingMore = $state(false);
  let loadError = $state<string | null>(null);
  let loadMoreError = $state<string | null>(null);
  let query = $state("");
  let expanded = $state(false);
  let checkpointsEnabled = $state<boolean | null>(null);
  let enabling = $state(false);
  let enableError = $state<string | null>(null);

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let fileListData = $state<TurnCheckpointFileList | null>(null);
  let filesLoading = $state(false);
  let filesError = $state<string | null>(null);
  let fileFilter = $state("");

  interface FilePatchState {
    loading: boolean;
    diff: TurnCheckpointDiff | null;
    error: string | null;
  }

  let expandedFiles = $state<Record<string, boolean>>({});
  let filePatches = $state<Record<string, FilePatchState>>({});
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);

  // Per-repo status popover state
  let popoverOpen = $state(false);
  let settingsError = $state<string | null>(null);

  // Inline Rewind preview drawer state (read-only preview, then Apply rewind)
  let previewTarget = $state<TurnCheckpointSummary | null>(null);
  let previewData = $state<TurnCheckpointRestorePreview | null>(null);
  let previewLoading = $state(false);
  let previewError = $state<string | null>(null);
  let overwriteConfirmed = $state(false);
  let rewindApplying = $state(false);
  let rewindError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let moreGuard: AsyncGuard | null = null;
  let filesGuard: AsyncGuard | null = null;
  let filePatchGuards = new Map<string, AsyncGuard>();
  let previewGuard: AsyncGuard | null = null;

  const settingsState = $derived($turnCheckpointSettingsStore);
  const settingsView = $derived(
    settingsState.repoPath === repoPath ? settingsState.view : null,
  );
  const settingsBusy = $derived(settingsState.loading || settingsState.saving);
  const statusLabel = $derived(formatCheckpointScopeLabel(settingsView));
  const checkpointsActive = $derived(settingsView?.effective_enabled ?? false);

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const visible = $derived(previewSlice(filtered, expanded, LIST_PREVIEW_ROWS));
  const applyAllowed = $derived(
    canApplyTurnCheckpointRewind(previewData, overwriteConfirmed, rewindApplying),
  );

  const filteredFiles = $derived.by(() => {
    const entries = fileListData?.files ?? [];
    const needle = fileFilter.trim().toLowerCase();
    if (!needle) return entries;
    return entries.filter(
      (file) =>
        file.path.toLowerCase().includes(needle) ||
        (file.old_path?.toLowerCase().includes(needle) ?? false),
    );
  });

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function cancelFilePatchGuards() {
    for (const guard of filePatchGuards.values()) guard.cancel();
    filePatchGuards.clear();
  }

  function resetFileState() {
    filesGuard?.cancel();
    cancelFilePatchGuards();
    fileListData = null;
    filesError = null;
    fileFilter = "";
    expandedFiles = {};
    filePatches = {};
  }

  function statusCodeFor(status: string): string {
    switch (status) {
      case "added":
        return "A";
      case "deleted":
        return "D";
      case "renamed":
        return "R";
      case "copied":
        return "C";
      case "typechange":
        return "T";
      default:
        return "M";
    }
  }

  function statusToneFor(status: string): string {
    switch (status) {
      case "added":
        return "ok";
      case "deleted":
        return "danger";
      case "renamed":
      case "copied":
        return "accent";
      default:
        return "neutral";
    }
  }

  async function refresh() {
    if (!repoPath) {
      listData = null;
      return;
    }
    listGuard?.cancel();
    moreGuard?.cancel();
    loadingMore = false;
    loadMoreError = null;
    const guard = createAsyncGuard();
    listGuard = guard;
    loading = true;
    loadError = null;
    try {
      const [next, settings] = await Promise.all([
        listTurnCheckpoints(repoPath, PAGE_SIZE),
        getTurnCheckpointSettings().catch(() => null),
      ]);
      if (guard.isLive()) {
        listData = next;
        if (settings !== null) {
          checkpointsEnabled = Boolean(settings.enabled);
        }
        if (selected && !next.entries.some((entry) => entry.id === selected?.id)) {
          selected = null;
          resetFileState();
        } else if (
          selected &&
          fileListData?.against &&
          !next.entries.some((entry) => entry.id === fileListData?.against)
        ) {
          againstPrevious = false;
          void loadFilesForSelected(false);
        }
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function loadMore() {
    if (!repoPath || !listData || loading || loadingMore || !listData.has_more) return;
    moreGuard?.cancel();
    const guard = createAsyncGuard();
    moreGuard = guard;
    loadingMore = true;
    loadMoreError = null;
    try {
      const next = await listTurnCheckpoints(repoPath, PAGE_SIZE, listData.next_offset);
      if (guard.isLive() && listData) {
        const seen = new Set(listData.entries.map((entry) => entry.id));
        const appended = next.entries.filter((entry) => !seen.has(entry.id));
        listData = {
          ...next,
          entries: [...listData.entries, ...appended],
        };
        expanded = true;
      }
    } catch (err) {
      if (guard.isLive()) loadMoreError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loadingMore = false;
    }
  }

  async function enableCheckpoints() {
    if (enabling) return;
    enabling = true;
    enableError = null;
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: true });
      checkpointsEnabled = Boolean(saved.enabled);
      if (checkpointsEnabled) {
        toastStore.success("Turn checkpoints enabled.");
      }
      if (repoPath) {
        void refreshTurnCheckpointSettings(repoPath).catch(() => {});
      }
    } catch (err) {
      enableError = describeError(err, "settings");
    } finally {
      enabling = false;
    }
  }

  async function handleRestore() {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    restoreError = null;
    try {
      await executeTurnCheckpointRestore(repoPath, selected, {
        confirm: askConfirm,
        restore: restoreTurnCheckpoint,
        refreshRepo: (path) => repoStore.refresh(path),
        refreshTurns: () => refresh(),
        notifySuccess: (message) => toastStore.success(message),
      });
    } catch (err) {
      restoreError = describeError(err, "restore");
    } finally {
      restoring = false;
    }
  }

  async function loadFilesForSelected(comparePrev: boolean) {
    if (!repoPath || !selected) return;
    const prevId = previousIdFor(selected.id);
    const against = comparePrev ? prevId : null;
    if (against === null && selected.parent === null) {
      filesLoading = false;
      resetFileState();
      return;
    }
    filesGuard?.cancel();
    resetFileState();
    const guard = createAsyncGuard();
    filesGuard = guard;
    filesLoading = true;
    try {
      const next = await listTurnCheckpointFiles(repoPath, selected.id, against);
      if (guard.isLive()) fileListData = next;
    } catch (err) {
      if (guard.isLive()) filesError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) filesLoading = false;
    }
  }

  async function loadPatchForFile(file: TurnCheckpointFileEntry) {
    if (!repoPath || !selected || !fileListData) return;
    const against = fileListData.against;
    const key = file.path;

    filePatchGuards.get(key)?.cancel();
    const guard = createAsyncGuard();
    filePatchGuards.set(key, guard);

    filePatches = {
      ...filePatches,
      [key]: { loading: true, diff: filePatches[key]?.diff ?? null, error: null },
    };

    try {
      const diff = await diffTurnCheckpointFile(repoPath, selected.id, file.path, {
        against,
        oldPath: file.old_path,
      });
      if (guard.isLive()) {
        filePatches = { ...filePatches, [key]: { loading: false, diff, error: null } };
      }
    } catch (err) {
      if (guard.isLive()) {
        filePatches = {
          ...filePatches,
          [key]: { loading: false, diff: null, error: describeError(err, "diff") },
        };
      }
    }
  }

  function toggleFile(file: TurnCheckpointFileEntry) {
    const key = file.path;
    const nextOpen = !expandedFiles[key];
    expandedFiles = { ...expandedFiles, [key]: nextOpen };
    if (nextOpen && !filePatches[key]?.diff && !filePatches[key]?.loading) {
      void loadPatchForFile(file);
    }
  }

  function openInDiffViewer() {
    if (!onCompare || !fileListData) return;
    onCompare(fileListData.base_commit, fileListData.commit);
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    resetFileState();
    restoreError = null;
    if (!hasPrev && entry.parent === null) {
      filesLoading = false;
      return;
    }
    void loadFilesForSelected(hasPrev);
  }

  function backToList() {
    filesGuard?.cancel();
    resetFileState();
    selected = null;
    restoreError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadFilesForSelected(comparePrev);
  }

  function closeRewindPreview() {
    previewGuard?.cancel();
    previewTarget = null;
    previewData = null;
    previewLoading = false;
    previewError = null;
    overwriteConfirmed = false;
    rewindError = null;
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
    rewindError = null;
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
    rewindApplying = true;
    rewindError = null;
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
      rewindError = describeError(err, "restore");
    } finally {
      rewindApplying = false;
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
      settingsError = describeError(err, "settings");
    }
  }

  async function toggleGlobalDefault() {
    if (settingsBusy) return;
    settingsError = null;
    const next = !(settingsView?.default_enabled ?? false);
    try {
      const view = await updateTurnCheckpointSettings({ repoPath, defaultEnabled: next });
      checkpointsEnabled = view.default_enabled;
      popoverOpen = false;
    } catch (err) {
      settingsError = describeError(err, "settings");
    }
  }

  function formatOverwrittenPaths(paths: readonly string[], total: number): string {
    if (paths.length === 0) return "";
    const shown = paths.slice(0, 3).join(", ");
    const remaining = total - Math.min(paths.length, 3);
    return remaining > 0 ? `${shown} +${remaining} more` : shown;
  }

  async function loadCheckpointFileLines(filePath: string): Promise<readonly string[] | null> {
    if (!repoPath || !fileListData?.commit) return null;
    try {
      const raw = await invoke<string>("cmd_get_file_content", {
        repoPath,
        filePath,
        commitId: fileListData.commit,
      });
      const split = raw.split(/\r?\n/);
      if (split.length > 0 && split[split.length - 1] === "") split.pop();
      return split;
    } catch (err) {
      toastStore.error(`Couldn't load context for ${filePath}: ${describeError(err, "diff")}`);
      return null;
    }
  }

  $effect(() => {
    void repoPath;
    backToList();
    closeRewindPreview();
    popoverOpen = false;
    settingsError = null;
    listData = null;
    expanded = false;
    loadMoreError = null;
    void refresh();
    if (repoPath) {
      void refreshTurnCheckpointSettings(repoPath).catch(() => {});
    }
    return () => {
      listGuard?.cancel();
      moreGuard?.cancel();
      filesGuard?.cancel();
      cancelFilePatchGuards();
      previewGuard?.cancel();
    };
  });

  function closePopover() {
    popoverOpen = false;
  }

  $effect(() => {
    if (!selected && !previewTarget && !popoverOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (popoverOpen) {
          closePopover();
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
    class="bg-background/80 p-2 space-y-2 text-micro"
    data-testid="rewind-preview-drawer"
  >
    <div class="flex items-center justify-between gap-1.5">
      <span class="gp-label">Rewind preview</span>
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
      <div class="rounded border border-border/65 bg-surface/60 space-y-0.5 overflow-hidden">
        <div class="px-2 py-1.5 flex items-start gap-1.5">
          <RotateCcwClock size={12} class="text-accent shrink-0 mt-0.5" />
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
            <TriangleAlert size={12} class="text-warn shrink-0 mt-0.5" />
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

      {#if rewindError}
        <div class="gp-notice break-words" data-tone="danger" role="alert">{rewindError}</div>
      {/if}

      <div class="pt-0.5 space-y-2">
        {#if previewData.dirty}
          <Checkbox
            label="Overwrite uncommitted changes"
            checked={overwriteConfirmed}
            disabled={rewindApplying}
            testId="rewind-overwrite-checkbox"
            onchange={(next) => (overwriteConfirmed = next)}
          />
        {/if}
        <div class="flex flex-wrap items-center justify-end gap-1.5">
          <button
            type="button"
            class="gp-btn text-micro!"
            data-size="sm"
            disabled={rewindApplying}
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
            {rewindApplying ? "Rewinding…" : "Apply rewind"}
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
      class="relative shrink-0 flex items-center justify-between gap-1.5 px-2.5 py-1.5 bg-background/40"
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
          class="absolute right-1.5 left-1.5 top-full mt-1 rounded-md border border-border bg-surface p-1.5 shadow-lg space-y-1 text-micro"
          style:z-index={LAYERS.MENU}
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
            <span>On (This repository)</span>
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
            <span>Off (This repository)</span>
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
            <span>Use global default ({settingsView?.default_enabled ? "On" : "Off"})</span>
            {#if settingsView?.repo_override === null}
              <Check size={12} class="text-accent shrink-0" />
            {/if}
          </button>
          <div class="pt-1">
            <button
              type="button"
              role="menuitemcheckbox"
              aria-checked={settingsView?.default_enabled ?? false}
              disabled={settingsBusy}
              class="w-full flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-background/70 text-text text-left"
              onclick={() => void toggleGlobalDefault()}
              data-testid="turn-checkpoints-global-toggle"
            >
              <span>Global default: {settingsView?.default_enabled ? "On" : "Off"}</span>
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
            {#if fileListData}
              {shortHash(fileListData.base_commit)} → {shortHash(fileListData.commit)}
            {:else}
              {shortHash(selected.commit)}
            {/if}
          </span>
          {#if onOpenTimeline}
            <button
              type="button"
              class="gp-btn text-micro! shrink-0"
              data-size="sm"
              data-testid="turns-panel-open-timeline"
              onclick={() => onOpenTimeline?.(selected?.id)}
              title="Open Checkpoint Timeline drawer with restore controls"
            >
              <Maximize2 size={11} />
              <span>Timeline</span>
            </button>
          {/if}
        </div>
        <button
          type="button"
          class="gp-btn text-micro! shrink-0"
          data-size="sm"
          aria-expanded={previewTarget?.id === selected.id}
          onclick={() => selected && void openRewindPreview(selected)}
          data-testid="turn-detail-rewind-btn"
          title="Preview what rewinding to this checkpoint changes before applying it"
        >
          <RotateCcw size={11} />
          <span>Preview rewind</span>
        </button>
        <button
          type="button"
          class="gp-btn-primary text-micro! shrink-0"
          data-size="sm"
          data-testid="turn-checkpoint-restore"
          disabled={restoring}
          onclick={() => void handleRestore()}
        >
          <RotateCcw size={11} class={restoring ? "animate-spin" : ""} />
          <span>{restoring ? "Restoring…" : "Restore"}</span>
        </button>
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
          <div class="rounded border border-accent/35 overflow-hidden">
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

        {#if onCompare && fileListData}
          <div class="space-y-1">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-testid="turn-checkpoint-open-diffviewer"
              title="Open base..commit in full-width DiffViewer (bypasses sidebar secret redaction)"
              onclick={openInDiffViewer}
            >
              <ExternalLink size={11} />
              <span>Open in DiffViewer</span>
            </button>
            <div class="text-micro text-textMuted">
              Full-width DiffViewer compare mode shows raw Git diffs without sidebar secret redaction.
            </div>
          </div>
        {/if}

        {#if restoreError}
          <div class="gp-notice" data-tone="danger" role="alert" data-testid="turn-checkpoint-restore-error">
            {restoreError}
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
        {:else if filesLoading}
          <div class="py-3 text-micro text-textMuted">Loading changed files…</div>
        {:else if filesError}
          <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
            <div>{filesError}</div>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => void loadFilesForSelected(againstPrevious)}
            >
              Try again
            </button>
          </div>
        {:else if fileListData}
          {#if fileListData.truncated}
            <div class="rounded border border-warn/35 bg-warn/10 px-2 py-1.5 text-micro text-textMuted">
              Changed file list was truncated at the capture limit.
            </div>
          {/if}

          {#if fileListData.files.length === 0}
            <div class="rounded border border-border/65 px-2.5 py-2 text-micro text-textMuted">
              No files changed in this turn.
            </div>
          {:else}
            <div class="flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
              <span>
                {fileListData.files.length} {fileListData.files.length === 1 ? "file" : "files"}
              </span>
              <span>Click a file to load its redacted patch</span>
            </div>

            {#if fileListData.files.length > 5}
              <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
                <Funnel size={11} class="shrink-0 text-textMuted" />
                <input
                  bind:value={fileFilter}
                  type="text"
                  placeholder="Filter changed files…"
                  aria-label="Filter changed files"
                  class="flex-1 min-w-0 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
                />
              </div>
            {/if}

            <div class="space-y-1">
              {#each filteredFiles as file (file.path)}
                {@const isOpen = Boolean(expandedFiles[file.path])}
                {@const patchState = filePatches[file.path]}
                <div class="rounded border border-border/65 bg-background/60 overflow-hidden">
                  <button
                    type="button"
                    class="w-full flex items-center gap-1.5 px-2 py-1.5 text-left hover:bg-background transition-colors"
                    aria-expanded={isOpen}
                    onclick={() => toggleFile(file)}
                  >
                    {#if isOpen}
                      <ChevronDown size={11} class="shrink-0 text-textMuted" />
                    {:else}
                      <ChevronRight size={11} class="shrink-0 text-textMuted" />
                    {/if}
                    <span class="gp-chip shrink-0 font-mono" data-tone={statusToneFor(file.status)}>
                      {statusCodeFor(file.status)}
                    </span>
                    <span
                      class="min-w-0 flex-1 truncate font-mono text-micro text-text"
                      title={file.old_path ? `${file.old_path} → ${file.path}` : file.path}
                    >
                      {#if file.old_path}
                        <span class="text-textMuted">{file.old_path} → </span>{file.path}
                      {:else}
                        {file.path}
                      {/if}
                    </span>
                    <span class="shrink-0 font-mono text-micro text-textMuted">
                      {#if file.binary}
                        bin
                      {:else}
                        <span class="text-ok">+{file.additions}</span>
                        <span class="text-danger">−{file.deletions}</span>
                      {/if}
                    </span>
                  </button>

                  {#if isOpen}
                    <div class="bg-background/40 px-2 pb-2 pt-1">
                      {#if patchState?.loading}
                        <div class="py-1 text-micro text-textMuted">Loading file diff…</div>
                      {:else if patchState?.error}
                        <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
                          <div>{patchState.error}</div>
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            onclick={() => void loadPatchForFile(file)}
                          >
                            Try again
                          </button>
                        </div>
                      {:else if patchState?.diff}
                        <UnifiedPatchView
                          patch={patchState.diff.patch}
                          repoPath={repoPath}
                          truncated={patchState.diff.truncated}
                          redacted={patchState.diff.redacted}
                          defaultExpandLimit={1}
                          emptyMessage="No textual diff recorded for this file."
                          loadFileLines={loadCheckpointFileLines}
                        />
                      {/if}
                    </div>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        {/if}

        <p class="text-micro text-textMuted leading-relaxed" data-testid="turn-checkpoint-restore-note">
          Restoring saves an undoable snapshot before updating files.
        </p>
      </div>
    {:else}
      <div class="shrink-0 flex items-center gap-1 px-2 py-1.5">
        <div class="gp-field-shell flex-1 min-w-0 flex items-center gap-1.5 rounded-full border border-edge bg-background px-2 py-0.5">
          <Funnel size={11} class="shrink-0 text-textMuted" />
          <input
            bind:value={query}
            type="text"
            placeholder="Filter turns…"
            aria-label="Filter turn checkpoints"
            class="flex-1 min-w-0 bg-transparent text-micro text-text placeholder:text-textMuted"
          />
        </div>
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
        {#if onOpenTimeline}
          <button
            type="button"
            class="gp-btn text-micro! shrink-0"
            data-size="sm"
            data-testid="turns-panel-open-timeline"
            onclick={() => onOpenTimeline?.()}
            title="Open Checkpoint Timeline drawer"
          >
            <Maximize2 size={11} />
            <span>Timeline</span>
          </button>
        {/if}
      </div>

      <div class="flex-1 min-h-0 overflow-y-auto p-1.5 space-y-1">
        {#if loading && !listData}
          <div class="p-2 text-micro text-textMuted">Loading turn checkpoints…</div>
        {:else if loadError}
          <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
            <div>{loadError}</div>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
          </div>
        {:else if filtered.length === 0}
          <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
            <RotateCcwClock size={16} />
            {#if listData?.entries.length}
              <span>No turns match filter.</span>
            {:else if checkpointsEnabled === false}
              <span class="font-medium text-text">Turn checkpoints are off.</span>
              <span class="opacity-75">
                Capture a worktree snapshot after each agent turn so you can inspect diffs and restore earlier states.
              </span>
              <button
                type="button"
                class="gp-btn-primary text-micro! mt-1"
                data-size="sm"
                data-testid="turn-checkpoints-enable"
                disabled={enabling}
                onclick={() => void enableCheckpoints()}
              >
                {enabling ? "Enabling…" : "Enable turn checkpoints"}
              </button>
              {#if enableError}
                <div class="gp-notice mt-1 text-left w-full" data-tone="danger" role="alert">
                  {enableError}
                </div>
              {/if}
            {:else}
              <span>No turn checkpoints recorded yet.</span>
              <span class="opacity-75">Agent turn snapshots appear here automatically after each turn.</span>
              <details class="mt-1 text-micro">
                <summary class="cursor-pointer hover:text-textPrimary">Technical details</summary>
                <p class="mt-1 opacity-75">Stored under <code>refs/gitpulse/turns/</code>.</p>
              </details>
            {/if}
          </div>
        {:else}
          {#each visible as entry (entry.id)}
            {@const omitted = totalOmittedFiles(entry.omissions)}
            {@const isPreviewing = previewTarget?.id === entry.id}
            <div
              class="rounded border overflow-hidden transition-colors {isPreviewing
                ? 'border-accent/65 bg-surface/80'
                : 'border-border/65 bg-background/60 hover:border-accent/65'}"
            >
              <div class="px-2 py-1.5 space-y-1 {isPreviewing ? 'bg-accent/10' : ''}">
                <div class="flex items-start justify-between gap-1.5">
                  <button
                    type="button"
                    class="flex-1 min-w-0 text-left text-micro font-medium text-text line-clamp-2 hover:text-accent transition-colors"
                    onclick={() => selectTurn(entry)}
                  >
                    {entry.label || entry.id}
                  </button>
                  <span class="shrink-0 font-mono text-micro text-textMuted">{formatRelativeTurnTime(entry.created_at)}</span>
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
              </div>
              {#if isPreviewing}
                {@render rewindPreviewDrawer(entry)}
              {/if}
            </div>
          {/each}
          <ListPreviewToggle total={filtered.length} noun="checkpoints" bind:expanded={expanded} />
          {#if loadMoreError}
            <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
              <div>{loadMoreError}</div>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadMore()}>Try again</button>
            </div>
          {/if}
          {#if listData?.has_more}
            <button
              type="button"
              class="gp-btn w-full"
              data-size="sm"
              disabled={loadingMore || loading}
              onclick={() => void loadMore()}
            >
              {loadingMore
                ? "Loading older checkpoints…"
                : `Load older checkpoints (${listData.entries.length} of ${listData.total})`}
            </button>
          {/if}
        {/if}
      </div>
    {/if}
  {/if}
</div>
