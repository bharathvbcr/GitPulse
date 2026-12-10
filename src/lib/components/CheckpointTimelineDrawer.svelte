<script lang="ts">
  import { RotateCcwClock, RefreshCw, RotateCcw, Search, ShieldAlert, X } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointPolicy,
    groupTurnsBySession,
    listTurnCheckpoints,
    nextTurnIndexForKey,
    repoDisplayNameFromCommonDir,
    restoreTurnCheckpoint,
    restoreTurnCheckpointFiles,
    saveTurnCheckpointPolicy,
    totalOmittedFiles,
    undoTurnCheckpointRestore,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointPolicyView,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import { splitUnifiedPatch, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import { repoStore } from "../stores/repoStore";
  import { describeError } from "../ui/copy/describeFailure";
  import { LAYERS } from "../ui/layers";
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";

  export interface LastRestoreNotice {
    opSnapshotSeq: number;
    opSnapshotRef: string;
    branch: string | null;
    mode: "full" | "files";
    fileCount: number;
    label: string;
  }

  interface Props {
    open: boolean;
    repoPath: string | null;
    branchName?: string | null;
    initialTurnId?: string | null;
    onClose: () => void;
    /** Optional preloaded state for deterministic tests and previews. */
    initialList?: TurnCheckpointList | null;
    initialPolicy?: TurnCheckpointPolicyView | null;
    initialDiff?: TurnCheckpointDiff | null;
    initialLastRestore?: LastRestoreNotice | null;
  }

  let {
    open,
    repoPath,
    branchName = null,
    initialTurnId = null,
    onClose,
    initialList = null,
    initialPolicy = null,
    initialDiff = null,
    initialLastRestore = null,
  }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let policy = $state<TurnCheckpointPolicyView | null>(null);
  let policySaving = $state(false);
  let policyError = $state<string | null>(null);

  let selectedId = $state<string | null>(null);
  let againstPrevious = $state(true);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let checkedPaths = $state<Record<string, boolean>>({});
  let activeFilePath = $state<string | null>(null);

  let restoring = $state(false);
  let restoreError = $state<string | null>(null);
  let lastRestore = $state<LastRestoreNotice | null>(null);
  let undoing = $state(false);
  let undoNotice = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let policyGuard: AsyncGuard | null = null;

  // Sync optional preloaded test/preview state before first effect runs.
  const effectiveList = $derived(listData ?? initialList);
  const effectivePolicy = $derived(policy ?? initialPolicy);
  const effectiveDiff = $derived(diffData ?? initialDiff);
  const effectiveLastRestore = $derived(lastRestore ?? initialLastRestore);

  const filteredEntries = $derived(filterTurnCheckpoints(effectiveList?.entries ?? [], query));
  const sessionGroups = $derived(groupTurnsBySession(filteredEntries));
  const flatVisibleEntries = $derived(sessionGroups.flatMap((g) => g.entries));

  const selected = $derived.by<TurnCheckpointSummary | null>(() => {
    const entries = flatVisibleEntries;
    if (entries.length === 0) return null;
    if (selectedId) {
      const found = entries.find((e) => e.id === selectedId);
      if (found) return found;
    }
    return entries[0];
  });

  const parsedFiles = $derived<UnifiedPatchFile[]>(
    effectiveDiff ? splitUnifiedPatch(effectiveDiff.patch) : [],
  );

  const selectedFilePaths = $derived.by(() =>
    parsedFiles.filter((file) => checkedPaths[file.path] ?? true).map((file) => file.path),
  );

  const activeFile = $derived.by<UnifiedPatchFile | null>(() => {
    if (parsedFiles.length === 0) return null;
    if (activeFilePath) {
      const found = parsedFiles.find((f) => f.path === activeFilePath);
      if (found) return found;
    }
    return parsedFiles[0];
  });

  const repoDisplayName = $derived.by(() => {
    if (effectivePolicy?.repo_common_dir) {
      return repoDisplayNameFromCommonDir(effectivePolicy.repo_common_dir);
    }
    if (repoPath) {
      return repoDisplayNameFromCommonDir(repoPath);
    }
    return "Repository";
  });

  const displayBranch = $derived.by(() => {
    const raw = branchName ?? selected?.branch ?? null;
    if (!raw) return null;
    return raw.replace(/^refs\/heads\//, "");
  });

  const repoBadgeLabel = $derived(
    displayBranch ? `${repoDisplayName} · ${displayBranch}` : repoDisplayName,
  );

  function previousIdFor(turnId: string): string | null {
    const entries = effectiveList?.entries ?? [];
    const idx = entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= entries.length) return null;
    return entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function resetCheckedForFiles(files: readonly UnifiedPatchFile[]) {
    const next: Record<string, boolean> = {};
    for (const file of files) {
      next[file.path] = true;
    }
    checkedPaths = next;
    activeFilePath = files[0]?.path ?? null;
  }

  async function loadPolicy() {
    if (!repoPath) return;
    policyGuard?.cancel();
    const guard = createAsyncGuard();
    policyGuard = guard;
    policyError = null;
    try {
      const next = await getTurnCheckpointPolicy(repoPath);
      if (guard.isLive()) {
        policy = next;
      }
    } catch (err) {
      if (guard.isLive()) {
        policyError = describeError(err, "settings");
      }
    }
  }

  async function toggleRepoCapture(next: boolean) {
    if (!repoPath || policySaving) return;
    policySaving = true;
    policyError = null;
    try {
      policy = await saveTurnCheckpointPolicy({
        repoPath,
        repoEnabled: next,
      });
    } catch (err) {
      policyError = describeError(err, "settings");
    } finally {
      policySaving = false;
    }
  }

  async function loadDiffFor(entry: TurnCheckpointSummary, comparePrev: boolean) {
    if (!repoPath) return;
    const prevId = previousIdFor(entry.id);
    const against = comparePrev ? prevId : null;
    if (against === null && entry.parent === null) {
      diffLoading = false;
      diffData = null;
      diffError = null;
      resetCheckedForFiles([]);
      return;
    }
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await diffTurnCheckpoint(repoPath, entry.id, against);
      if (guard.isLive()) {
        diffData = next;
        resetCheckedForFiles(splitUnifiedPatch(next.patch));
      }
    } catch (err) {
      if (guard.isLive()) {
        diffError = describeError(err, "diff");
      }
    } finally {
      if (guard.isLive()) {
        diffLoading = false;
      }
    }
  }

  async function refreshList() {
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
      const next = await listTurnCheckpoints(repoPath, 100);
      if (guard.isLive()) {
        listData = next;
        const target =
          (selectedId && next.entries.find((e) => e.id === selectedId)) ||
          (initialTurnId && next.entries.find((e) => e.id === initialTurnId)) ||
          next.entries[0] ||
          null;
        if (target) {
          selectTurn(target);
        } else {
          selectedId = null;
          diffData = null;
          resetCheckedForFiles([]);
        }
      }
    } catch (err) {
      if (guard.isLive()) {
        loadError = describeError(err, "history");
      }
    } finally {
      if (guard.isLive()) {
        loading = false;
      }
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selectedId = entry.id;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    restoreError = null;
    diffData = null;
    diffError = null;
    if (!hasPrev && entry.parent === null) {
      diffLoading = false;
      resetCheckedForFiles([]);
      return;
    }
    void loadDiffFor(entry, hasPrev);
  }

  function setCompareMode(comparePrev: boolean) {
    if (!selected) return;
    againstPrevious = comparePrev;
    void loadDiffFor(selected, comparePrev);
  }

  function setFileChecked(path: string, checked: boolean) {
    checkedPaths = { ...checkedPaths, [path]: checked };
  }

  function setAllFilesChecked(checked: boolean) {
    const next: Record<string, boolean> = {};
    for (const file of parsedFiles) {
      next[file.path] = checked;
    }
    checkedPaths = next;
  }

  async function handleRestoreFullTurn() {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    restoreError = null;
    undoNotice = null;
    try {
      const res = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force: true });
      lastRestore = {
        opSnapshotSeq: res.op_snapshot_seq,
        opSnapshotRef: res.op_snapshot_ref,
        branch: res.branch?.replace(/^refs\/heads\//, "") ?? displayBranch,
        mode: "full",
        fileCount: selected.files,
        label: selected.label || selected.id,
      };
      await repoStore.refresh(repoPath);
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      restoring = false;
    }
  }

  async function handleRestoreSelectedFiles() {
    if (!repoPath || !selected || restoring || selectedFilePaths.length === 0) return;
    restoring = true;
    restoreError = null;
    undoNotice = null;
    try {
      const res = await restoreTurnCheckpointFiles(
        repoPath,
        selected.ref_name,
        selectedFilePaths,
        { force: true },
      );
      lastRestore = {
        opSnapshotSeq: res.op_snapshot_seq,
        opSnapshotRef: res.op_snapshot_ref,
        branch: res.branch?.replace(/^refs\/heads\//, "") ?? displayBranch,
        mode: "files",
        fileCount: res.restored_paths.length,
        label: selected.label || selected.id,
      };
      await repoStore.refresh(repoPath);
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      restoring = false;
    }
  }

  async function handleUndoRestore() {
    const notice = effectiveLastRestore;
    if (!repoPath || !notice || undoing) return;
    undoing = true;
    restoreError = null;
    try {
      const result = await undoTurnCheckpointRestore(repoPath, notice.opSnapshotSeq, true);
      undoNotice = `Restored pre-restore snapshot #${result.output.seq}.`;
      lastRestore = null;
      await repoStore.refresh(repoPath);
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      undoing = false;
    }
  }

  function handleKeyDown(event: KeyboardEvent) {
    if (!open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    const target = event.target as HTMLElement | null;
    const isInput =
      target &&
      (target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.isContentEditable);
    if (isInput && event.key !== "ArrowDown" && event.key !== "ArrowUp") {
      return;
    }
    const currentIndex = selected
      ? flatVisibleEntries.findIndex((e) => e.id === selected.id)
      : -1;
    const nextIdx = nextTurnIndexForKey(currentIndex, flatVisibleEntries.length, event.key);
    if (nextIdx !== null && nextIdx !== currentIndex) {
      event.preventDefault();
      const nextEntry = flatVisibleEntries[nextIdx];
      if (nextEntry) {
        selectTurn(nextEntry);
      }
    }
  }

  $effect(() => {
    if (!open) return;
    void repoPath;
    if (!initialList) {
      void refreshList();
    }
    if (!initialPolicy) {
      void loadPolicy();
    }
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      window.removeEventListener("keydown", handleKeyDown, true);
      listGuard?.cancel();
      diffGuard?.cancel();
      policyGuard?.cancel();
    };
  });
</script>

{#if open}
  <div
    class="fixed inset-0 flex justify-end bg-black/55"
    style="z-index: {LAYERS.MODAL};"
    data-testid="checkpoint-timeline-backdrop"
    role="presentation"
    onclick={(event) => {
      if (event.target === event.currentTarget) onClose();
    }}
  >
    <div
      class="flex h-full w-[min(86vw,1180px)] min-w-[min(100vw,740px)] flex-col bg-surface shadow-2xl"
      role="dialog"
      aria-modal="true"
      aria-label="Checkpoint Timeline"
      data-testid="checkpoint-timeline-drawer"
    >
      <!-- Top Header Bar -->
      <header class="flex h-12 shrink-0 items-center justify-between gap-4 bg-surfaceElevated px-4">
        <div class="flex min-w-0 items-center gap-3">
          <div class="flex items-center gap-2">
            <RotateCcwClock size={16} class="text-accent shrink-0" />
            <h1 class="text-sm font-semibold tracking-tight text-textPrimary">Checkpoint Timeline</h1>
          </div>
          <span
            class="gp-chip font-mono text-micro truncate"
            data-tone="neutral"
            data-testid="checkpoint-drawer-repo-badge"
          >
            {repoBadgeLabel}
          </span>
        </div>

        <div class="flex shrink-0 items-center gap-3">
          <div class="flex items-center gap-2" data-testid="checkpoint-drawer-repo-policy">
            <span class="text-micro font-medium text-textPrimary">Capture in this repository</span>
            <Toggle
              ariaLabel="Capture turn checkpoints in this repository"
              checked={effectivePolicy?.effective_enabled ?? false}
              disabled={!repoPath || policySaving}
              onchange={(next) => void toggleRepoCapture(next)}
            />
          </div>
          <span class="h-3.5 w-px bg-border" aria-hidden="true"></span>
          <span
            class="text-micro text-textMuted"
            data-testid="checkpoint-drawer-global-default"
            title={effectivePolicy?.repo_override !== null && effectivePolicy?.repo_override !== undefined
              ? "Overridden for this repository"
              : "Inheriting host-wide default"}
          >
            Global default: {effectivePolicy?.default_enabled ? "On" : "Off"}
          </span>
          <button
            type="button"
            class="gp-icon-btn text-textMuted"
            data-size="sm"
            aria-label="Close checkpoint timeline"
            data-testid="checkpoint-drawer-close"
            onclick={onClose}
          >
            <X size={16} />
          </button>
        </div>
      </header>

      {#if policyError}
        <div class="gp-notice mx-4 mt-2 shrink-0" data-tone="danger" role="alert">
          {policyError}
        </div>
      {/if}

      <!-- Split Two-Pane Body -->
      <div class="flex min-h-0 flex-1 gap-px bg-border/35">
        <!-- Left Pane: Filter + Session-Grouped Turns -->
        <section
          class="flex h-full w-[300px] shrink-0 flex-col bg-background"
          aria-label="Turn checkpoints list"
        >
          <div class="flex items-center gap-1.5 bg-surfaceElevated/40 p-2.5">
            <div class="relative flex-1">
              <Search
                size={13}
                class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted"
              />
              <input
                bind:value={query}
                type="text"
                placeholder="Filter turns…"
                aria-label="Filter turn checkpoints"
                data-testid="checkpoint-drawer-filter"
                class="h-7 w-full rounded-md border border-border/65 bg-surface pl-8 pr-2.5 text-micro text-textPrimary outline-none placeholder:text-textMuted focus:border-accent"
              />
            </div>
            <button
              type="button"
              class="gp-icon-btn text-textMuted"
              data-size="sm"
              aria-label="Refresh turn checkpoints"
              title="Refresh turn checkpoints"
              disabled={loading}
              onclick={() => void refreshList()}
            >
              <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
            </button>
          </div>

          <div
            class="min-h-0 flex-1 overflow-y-auto px-2 py-2"
            role="listbox"
            aria-label="Captured agent turns"
            data-testid="checkpoint-drawer-turns-list"
          >
            {#if loading && !effectiveList}
              <div class="px-2 py-4 text-micro text-textMuted">Loading turn checkpoints…</div>
            {:else if loadError}
              <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
                <div>{loadError}</div>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void refreshList()}>
                  Try again
                </button>
              </div>
            {:else if sessionGroups.length === 0}
              <div class="flex flex-col items-center justify-center gap-1.5 px-4 py-8 text-center text-micro text-textMuted">
                <RotateCcwClock size={18} />
                <span>
                  {effectiveList?.entries.length
                    ? "No turns match filter."
                    : "No turn checkpoints captured yet."}
                </span>
                <span class="opacity-75">
                  Enable capture for this repository in the header to record agent turn snapshots.
                </span>
              </div>
            {:else}
              {#each sessionGroups as group, groupIdx (group.key)}
                <div
                  class="px-2 py-1.5 {groupIdx > 0 ? 'mt-3' : ''}"
                  data-testid="checkpoint-session-group"
                >
                  <span class="gp-label font-mono text-micro text-textMuted">
                    {group.label}{#if group.dayLabel} · {group.dayLabel}{/if}
                  </span>
                </div>
                <div class="space-y-1">
                  {#each group.entries as entry (entry.id)}
                    {@const isActive = selected?.id === entry.id}
                    {@const omitted = totalOmittedFiles(entry.omissions)}
                    <button
                      type="button"
                      role="option"
                      aria-selected={isActive}
                      data-testid="checkpoint-turn-row"
                      data-turn-id={entry.id}
                      class="w-full rounded-md px-2.5 py-2 text-left transition-colors {isActive
                        ? 'bg-surfaceHover text-textPrimary ring-1 ring-inset ring-accent/60'
                        : 'text-textMuted hover:bg-surfaceHover/50 hover:text-textPrimary'}"
                      onclick={() => selectTurn(entry)}
                    >
                      <div class="flex items-center justify-between gap-2">
                        <span class="truncate text-micro font-medium {isActive ? 'text-textPrimary' : ''}">
                          {entry.label || entry.id}
                        </span>
                        <span class="shrink-0 font-mono text-micro text-textMuted">
                          {formatRelativeTurnTime(entry.created_at)}
                        </span>
                      </div>
                      <div class="mt-1 flex items-center justify-between font-mono text-micro text-textMuted">
                        <span>{entry.files} {entry.files === 1 ? "file" : "files"}</span>
                        <span class="flex items-center gap-1.5 tabular-nums">
                          {#if omitted > 0}
                            <span class="text-warn" title="{omitted} omitted files">!{omitted}</span>
                          {/if}
                          <span class="text-ok">+{entry.additions}</span>
                          <span class="text-danger">-{entry.deletions}</span>
                        </span>
                      </div>
                    </button>
                  {/each}
                </div>
              {/each}
            {/if}
          </div>
        </section>

        <!-- Right Pane: Turn Actions, Selective File Checklist, Unified Diff -->
        <section class="flex h-full min-w-0 flex-1 flex-col bg-surface">
          {#if selected}
            <!-- Turn Action Bar -->
            <div class="flex h-12 shrink-0 items-center justify-between gap-3 bg-surfaceElevated/60 px-4">
              <div class="flex min-w-0 items-center gap-3">
                <h2
                  class="truncate text-meta font-semibold text-textPrimary"
                  data-testid="checkpoint-active-turn-title"
                >
                  {selected.label || selected.id}
                </h2>
                {#if previousTurnId && selected.parent !== null}
                  <div class="gp-segmented shrink-0 p-0.5!" role="group" aria-label="Diff base">
                    <button
                      type="button"
                      class="gp-seg-btn px-2! text-micro"
                      aria-pressed={againstPrevious}
                      data-active={againstPrevious ? "true" : "false"}
                      onclick={() => setCompareMode(true)}
                    >
                      Previous turn
                    </button>
                    <button
                      type="button"
                      class="gp-seg-btn px-2! text-micro"
                      aria-pressed={!againstPrevious}
                      data-active={!againstPrevious ? "true" : "false"}
                      onclick={() => setCompareMode(false)}
                    >
                      Since HEAD
                    </button>
                  </div>
                {/if}
              </div>

              <div class="flex shrink-0 items-center gap-2">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="checkpoint-restore-selected-btn"
                  disabled={restoring || selectedFilePaths.length === 0}
                  onclick={() => void handleRestoreSelectedFiles()}
                >
                  Restore selected ({selectedFilePaths.length})
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  data-testid="checkpoint-restore-full-btn"
                  disabled={restoring}
                  onclick={() => void handleRestoreFullTurn()}
                >
                  Restore full turn
                </button>
              </div>
            </div>

            {#if restoreError}
              <div class="gp-notice mx-4 mt-2 shrink-0" data-tone="danger" role="alert" data-testid="checkpoint-restore-error">
                {restoreError}
              </div>
            {/if}

            {#if totalOmittedFiles(selected.omissions) > 0 || selected.omissions.wholesale}
              <div class="mx-4 mt-2 shrink-0 rounded-md border border-warn/35 bg-warn/10 px-3 py-1.5 text-micro">
                <div class="flex items-center gap-1.5 font-medium text-textPrimary">
                  <ShieldAlert size={12} class="shrink-0 text-warn" />
                  <span>Checkpoint omissions:</span>
                  <span class="font-normal text-textMuted">
                    {formatOmissionSummary(selected.omissions).join(" · ")}
                  </span>
                </div>
              </div>
            {/if}

            <!-- Compact Selectable File Checklist -->
            {#if parsedFiles.length > 0}
              <div
                class="max-h-44 shrink-0 overflow-y-auto bg-surfaceElevated/35 px-4 py-2"
                data-testid="checkpoint-file-checklist"
              >
                {#if parsedFiles.length > 1}
                  <div class="mb-1 flex items-center justify-between text-micro text-textMuted">
                    <span>{selectedFilePaths.length} of {parsedFiles.length} files selected for restore</span>
                    <div class="flex items-center gap-2">
                      <button
                        type="button"
                        class="hover:text-textPrimary"
                        onclick={() => setAllFilesChecked(true)}
                      >
                        Select all
                      </button>
                      <button
                        type="button"
                        class="hover:text-textPrimary"
                        onclick={() => setAllFilesChecked(false)}
                      >
                        Clear
                      </button>
                    </div>
                  </div>
                {/if}
                <div class="space-y-0.5">
                  {#each parsedFiles as file (file.path)}
                    {@const isChecked = checkedPaths[file.path] ?? true}
                    {@const isFocused = activeFile?.path === file.path}
                    <div
                      class="flex h-7 items-center justify-between gap-2 rounded px-2 transition-colors {isFocused
                        ? 'bg-surfaceHover text-textPrimary'
                        : 'text-textMuted hover:bg-surfaceHover/50'}"
                      data-testid="checkpoint-file-row"
                    >
                      <div class="flex min-w-0 flex-1 items-center gap-2">
                        <Checkbox
                          checked={isChecked}
                          ariaLabel={`Select ${file.path} for restore`}
                          onchange={(next) => setFileChecked(file.path, next)}
                        />
                        <button
                          type="button"
                          class="min-w-0 flex-1 truncate text-left font-mono text-micro {isFocused
                            ? 'text-textPrimary'
                            : 'text-textMuted hover:text-textPrimary'}"
                          onclick={() => (activeFilePath = file.path)}
                        >
                          {file.path}
                        </button>
                      </div>
                      <div class="flex shrink-0 items-center gap-2 font-mono text-micro tabular-nums">
                        <span class="text-ok">+{file.additions}</span>
                        <span class={file.deletions > 0 ? "text-danger" : "text-textMuted"}>
                          -{file.deletions}
                        </span>
                      </div>
                    </div>
                  {/each}
                </div>
              </div>
            {/if}

            <!-- Unified Diff Area -->
            <div class="min-h-0 flex-1 overflow-auto bg-background font-mono text-xs" data-testid="checkpoint-diff-viewer">
              {#if !previousTurnId && selected.parent === null}
                <div class="p-6 text-center text-micro text-textMuted">
                  Initial checkpoint has no parent commit or earlier turn to diff against.
                </div>
              {:else if diffLoading}
                <div class="p-6 text-micro text-textMuted">Loading turn diff…</div>
              {:else if diffError}
                <div class="gp-notice m-4 space-y-2" data-tone="danger" role="alert">
                  <div>{diffError}</div>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={() => selected && void loadDiffFor(selected, againstPrevious)}
                  >
                    Try again
                  </button>
                </div>
              {:else if activeFile}
                {#if effectiveDiff?.redacted || effectiveDiff?.truncated}
                  <div class="bg-warn/10 px-4 py-1.5 font-sans text-micro text-textPrimary">
                    {#if effectiveDiff.redacted}Potential secrets or env values were redacted. {/if}
                    {#if effectiveDiff.truncated}Diff output was truncated at the inline preview cap.{/if}
                  </div>
                {/if}
                {#if activeFile.binary}
                  <div class="p-6 font-sans text-micro text-textMuted">
                    Binary file changed ({activeFile.path}).
                  </div>
                {:else if activeFile.hunks.length === 0}
                  <div class="p-6 font-sans text-micro text-textMuted">
                    No textual hunks recorded for {activeFile.path}.
                  </div>
                {:else}
                  {#each activeFile.hunks as hunk, hunkIdx (`${activeFile.path}:${hunkIdx}`)}
                    <div
                      class="sticky top-0 flex h-8 items-center justify-between bg-surfaceElevated px-4"
                      style="z-index: {LAYERS.STICKY};"
                    >
                      <span class="truncate text-micro text-accent">{hunk.header}</span>
                    </div>
                    <div>
                      {#each hunk.lines as line, lineIdx (`${hunkIdx}:${lineIdx}`)}
                        <div
                          class="flex leading-6 {line.kind === 'add'
                            ? 'bg-ok/10 text-textPrimary'
                            : line.kind === 'del'
                              ? 'bg-danger/10 text-textPrimary'
                              : 'text-textMuted'}"
                        >
                          <span class="w-10 shrink-0 select-none bg-background/80 pr-2 text-right text-micro tabular-nums {line.kind === 'del' ? 'text-danger/80' : 'text-textMuted/70'}">
                            {line.oldLine ?? ""}
                          </span>
                          <span class="w-10 shrink-0 select-none bg-background/80 pr-2 text-right text-micro tabular-nums {line.kind === 'add' ? 'text-ok/80' : 'text-textMuted/70'}">
                            {line.newLine ?? ""}
                          </span>
                          <pre class="overflow-x-auto px-3">{#if line.kind === 'add'}<span class="mr-1 text-ok">+</span>{:else if line.kind === 'del'}<span class="mr-1 text-danger">-</span>{:else}<span class="mr-1 opacity-0"> </span>{/if}{line.text}</pre>
                        </div>
                      {/each}
                    </div>
                  {/each}
                {/if}
              {:else}
                <div class="p-6 font-sans text-micro text-textMuted">
                  No textual diff recorded for this turn.
                </div>
              {/if}
            </div>
          {:else}
            <div class="flex flex-1 flex-col items-center justify-center gap-2 p-8 text-center text-micro text-textMuted">
              <RotateCcwClock size={22} />
              <p>Select a turn checkpoint on the left to inspect its diff or restore files.</p>
            </div>
          {/if}
        </section>
      </div>

      <!-- Bottom Undo Strip -->
      {#if effectiveLastRestore || undoNotice}
        <footer
          class="flex h-10 shrink-0 items-center justify-between gap-3 bg-surfaceElevated px-4"
          data-testid="checkpoint-undo-bar"
        >
          <div class="flex min-w-0 items-center gap-2">
            <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-ok" aria-hidden="true"></span>
            <span class="truncate font-mono text-micro text-textMuted">
              {#if effectiveLastRestore}
                Snapshot #{effectiveLastRestore.opSnapshotSeq} saved before last restore
                {#if effectiveLastRestore.mode === "files"}
                  · {effectiveLastRestore.fileCount} {effectiveLastRestore.fileCount === 1 ? "file" : "files"}
                {/if}
                {#if effectiveLastRestore.branch}
                  · HEAD on {effectiveLastRestore.branch}
                {/if}
              {:else if undoNotice}
                {undoNotice}
              {/if}
            </span>
          </div>
          {#if effectiveLastRestore}
            <button
              type="button"
              class="gp-btn shrink-0 rounded-full!"
              data-size="sm"
              data-testid="checkpoint-undo-btn"
              disabled={undoing}
              onclick={() => void handleUndoRestore()}
            >
              <RotateCcw size={12} />
              <span>{undoing ? "Undoing…" : "Undo restore"}</span>
            </button>
          {/if}
        </footer>
      {/if}
    </div>
  </div>
{/if}
