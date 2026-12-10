<script lang="ts">
  import {
    ArrowLeft,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    FileDiff,
    Filter,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeRestoreError,
    listTurnCheckpointFiles,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointFile,
    type TurnCheckpointFileList,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
  }

  type RestoreState =
    | { kind: "idle" }
    | { kind: "confirm" }
    | { kind: "running"; force: boolean }
    | { kind: "dirty"; error: string }
    | { kind: "error"; error: string }
    | { kind: "done"; result: TurnCheckpointRestore };

  let { repoPath }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let fileListData = $state<TurnCheckpointFileList | null>(null);
  let fileListLoading = $state(false);
  let fileListError = $state<string | null>(null);
  let fileFilter = $state("");

  let expandedFiles = $state<Record<string, boolean>>({});
  let fileDiffs = $state<Record<string, TurnCheckpointDiff>>({});
  let fileLoading = $state<Record<string, boolean>>({});
  let fileErrors = $state<Record<string, string>>({});

  let restoreState = $state<RestoreState>({ kind: "idle" });

  let listGuard: AsyncGuard | null = null;
  let filesGuard: AsyncGuard | null = null;
  let restoreGuard: AsyncGuard | null = null;
  const perFileGuards = new Map<string, AsyncGuard>();

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

  const visibleFiles = $derived.by(() => {
    const files = fileListData?.files ?? [];
    const needle = fileFilter.trim().toLowerCase();
    if (!needle) return files;
    return files.filter(
      (f) =>
        f.path.toLowerCase().includes(needle) ||
        (f.old_path?.toLowerCase().includes(needle) ?? false),
    );
  });

  const fileTotals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const file of fileListData?.files ?? []) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function cancelPerFileGuards() {
    for (const guard of perFileGuards.values()) {
      guard.cancel();
    }
    perFileGuards.clear();
  }

  function resetAccordionState() {
    cancelPerFileGuards();
    expandedFiles = {};
    fileDiffs = {};
    fileLoading = {};
    fileErrors = {};
    fileFilter = "";
  }

  function statusTone(status: string): string {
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
    const guard = createAsyncGuard();
    listGuard = guard;
    loading = true;
    loadError = null;
    try {
      const next = await listTurnCheckpoints(repoPath, 60);
      if (guard.isLive()) {
        listData = next;
        if (selected) {
          const updated = next.entries.find((entry) => entry.id === selected?.id) ?? null;
          if (!updated) {
            selected = null;
            fileListData = null;
            resetAccordionState();
          } else {
            selected = updated;
          }
        }
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function loadFilesForSelected(comparePrev: boolean) {
    if (!repoPath || !selected) return;
    const prevId = previousIdFor(selected.id);
    const against = comparePrev ? prevId : null;
    if (against === null && selected.parent === null) {
      fileListLoading = false;
      fileListData = null;
      fileListError = null;
      resetAccordionState();
      return;
    }
    filesGuard?.cancel();
    resetAccordionState();
    const guard = createAsyncGuard();
    filesGuard = guard;
    fileListLoading = true;
    fileListError = null;
    try {
      const next = await listTurnCheckpointFiles(repoPath, selected.id, against);
      if (guard.isLive()) fileListData = next;
    } catch (err) {
      if (guard.isLive()) fileListError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) fileListLoading = false;
    }
  }

  async function loadFileDiff(filePath: string) {
    if (!repoPath || !selected) return;
    const prevId = previousIdFor(selected.id);
    const against = againstPrevious ? prevId : null;
    perFileGuards.get(filePath)?.cancel();
    const guard = createAsyncGuard();
    perFileGuards.set(filePath, guard);
    fileLoading = { ...fileLoading, [filePath]: true };
    const nextErrors = { ...fileErrors };
    delete nextErrors[filePath];
    fileErrors = nextErrors;
    try {
      const diff = await diffTurnCheckpoint(repoPath, selected.id, against, filePath);
      if (guard.isLive()) {
        fileDiffs = { ...fileDiffs, [filePath]: diff };
      }
    } catch (err) {
      if (guard.isLive()) {
        fileErrors = { ...fileErrors, [filePath]: describeError(err, "diff") };
      }
    } finally {
      if (guard.isLive()) {
        fileLoading = { ...fileLoading, [filePath]: false };
      }
    }
  }

  function toggleFile(file: TurnCheckpointFile) {
    const isOpen = !!expandedFiles[file.path];
    const nextOpen = !isOpen;
    expandedFiles = { ...expandedFiles, [file.path]: nextOpen };
    if (nextOpen && !fileDiffs[file.path] && !fileLoading[file.path]) {
      void loadFileDiff(file.path);
    }
  }

  function requestRestore() {
    if (!selected || restoreState.kind === "running") return;
    restoreState = { kind: "confirm" };
  }

  function cancelRestore() {
    restoreGuard?.cancel();
    restoreState = { kind: "idle" };
  }

  async function executeRestore(force: boolean) {
    if (!repoPath || !selected) return;
    restoreGuard?.cancel();
    const guard = createAsyncGuard();
    restoreGuard = guard;
    restoreState = { kind: "running", force };
    try {
      const result = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force });
      if (!guard.isLive()) return;
      restoreState = { kind: "done", result };
      void refresh();
    } catch (err) {
      if (!guard.isLive()) return;
      const message = describeError(err, "history");
      if (!force && isDirtyWorktreeRestoreError(err)) {
        restoreState = { kind: "dirty", error: message };
      } else {
        restoreState = { kind: "error", error: message };
      }
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    restoreGuard?.cancel();
    restoreState = { kind: "idle" };
    selected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    fileListData = null;
    fileListError = null;
    resetAccordionState();
    if (!hasPrev && entry.parent === null) {
      fileListLoading = false;
      return;
    }
    void loadFilesForSelected(hasPrev);
  }

  function backToList() {
    filesGuard?.cancel();
    restoreGuard?.cancel();
    resetAccordionState();
    restoreState = { kind: "idle" };
    selected = null;
    fileListData = null;
    fileListError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadFilesForSelected(comparePrev);
  }

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
    void refresh();
    return () => {
      listGuard?.cancel();
      filesGuard?.cancel();
      restoreGuard?.cancel();
      cancelPerFileGuards();
    };
  });

  $effect(() => {
    if (!selected) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (restoreState.kind === "confirm" || restoreState.kind === "dirty") {
          cancelRestore();
        } else {
          backToList();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta">
  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else if selected}
    <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5">
      <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
        <ArrowLeft size={11} />
        <span>Turns</span>
      </button>
      <span class="font-mono text-micro text-textMuted truncate">
        {#if fileListData}
          {shortHash(fileListData.base_commit)} → {shortHash(fileListData.commit)}
        {:else}
          {shortHash(selected.commit)}
        {/if}
      </span>
      <button
        type="button"
        class="gp-btn text-micro! shrink-0"
        data-size="sm"
        data-testid="turn-restore-btn"
        disabled={restoreState.kind === "running"}
        onclick={requestRestore}
      >
        <RotateCcw size={11} />
        <span>Restore</span>
      </button>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
      {#if restoreState.kind === "confirm"}
        <div
          class="rounded border border-accent/40 bg-accent/10 px-2.5 py-2 text-micro space-y-1.5"
          data-testid="turn-restore-confirm"
          role="region"
          aria-label="Confirm checkpoint restore"
        >
          <div class="text-text">
            Restore worktree to <code class="font-mono">{shortHash(selected.commit)}</code>? A pre-restore snapshot will be saved so you can undo.
          </div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="turn-restore-confirm-btn"
              onclick={() => void executeRestore(false)}
            >
              Confirm restore
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="ghost"
              onclick={cancelRestore}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else if restoreState.kind === "running"}
        <div class="rounded border border-border px-2.5 py-2 text-micro text-textMuted" data-testid="turn-restore-running">
          {restoreState.force ? "Force restoring checkpoint…" : "Restoring checkpoint…"}
        </div>
      {:else if restoreState.kind === "dirty"}
        <div class="gp-notice flex-col! items-stretch! gap-1.5!" data-tone="danger" data-testid="turn-restore-dirty" role="alert">
          <div class="font-medium">{restoreState.error}</div>
          <div class="text-textMuted">
            Forcing will overwrite uncommitted changes in the worktree (a pre-restore snapshot is still saved).
          </div>
          <div class="flex items-center gap-1.5 pt-0.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="danger"
              data-testid="turn-force-restore-btn"
              onclick={() => void executeRestore(true)}
            >
              Force restore
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="ghost"
              onclick={cancelRestore}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else if restoreState.kind === "error"}
        <div class="gp-notice flex-col! items-stretch! gap-1.5!" data-tone="danger" data-testid="turn-restore-error" role="alert">
          <div>{restoreState.error}</div>
          <div>
            <button type="button" class="gp-btn" data-size="sm" onclick={cancelRestore}>Dismiss</button>
          </div>
        </div>
      {:else if restoreState.kind === "done"}
        <div
          class="rounded border border-ok/40 bg-ok/10 px-2.5 py-2 text-micro space-y-1"
          data-testid="turn-restore-success"
          role="status"
        >
          <div class="flex items-center justify-between gap-2">
            <span class="flex items-center gap-1 font-medium text-text">
              <CheckCircle2 size={12} class="text-ok shrink-0" />
              <span>Restored to {shortHash(restoreState.result.commit)}</span>
            </span>
            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={cancelRestore}>
              Dismiss
            </button>
          </div>
          <div class="text-textMuted break-all">
            Undo snapshot: <code class="font-mono text-text" data-testid="turn-restore-snapshot-ref">{restoreState.result.op_snapshot_ref}</code>
          </div>
        </div>
      {/if}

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
      {:else if fileListLoading}
        <div class="py-3 text-micro text-textMuted">Loading changed files…</div>
      {:else if fileListError}
        <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
          <div>{fileListError}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadFilesForSelected(againstPrevious)}>
            Try again
          </button>
        </div>
      {:else if fileListData}
        {#if fileListData.truncated}
          <div class="rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text">
            File list exceeded the capture limit and was truncated.
          </div>
        {/if}

        {#if fileListData.files.length === 0}
          <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-micro text-textMuted">
            <FileDiff size={14} />
            <span>No textual diff recorded for this turn.</span>
          </div>
        {:else}
          <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
            <span>
              {fileListData.files.length} {fileListData.files.length === 1 ? "file" : "files"} ·
              <span class="text-ok">+{fileTotals.additions}</span>
              <span class="mx-0.5">/</span>
              <span class="text-danger">−{fileTotals.deletions}</span>
            </span>
          </div>

          {#if fileListData.files.length > 4}
            <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
              <Filter size={11} class="shrink-0 text-textMuted" />
              <input
                bind:value={fileFilter}
                type="text"
                placeholder="Filter files…"
                aria-label="Filter changed files"
                class="flex-1 min-w-0 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
              />
            </div>
          {/if}

          <div class="space-y-1.5" data-testid="turn-file-accordion">
            {#each visibleFiles as file (file.path)}
              {@const open = !!expandedFiles[file.path]}
              {@const isLoading = !!fileLoading[file.path]}
              {@const errMsg = fileErrors[file.path]}
              {@const patchData = fileDiffs[file.path]}
              <div class="rounded border border-border bg-background overflow-hidden" data-testid="turn-file-item">
                <button
                  type="button"
                  class="w-full flex items-center justify-between gap-2 px-2 py-1.5 text-left hover:bg-background/80 transition-colors"
                  aria-expanded={open}
                  data-testid="turn-file-toggle"
                  title={file.old_path && file.status === "renamed" ? `${file.old_path} → ${file.path}` : file.path}
                  onclick={() => toggleFile(file)}
                >
                  <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
                    {#if open}
                      <ChevronDown size={13} class="shrink-0 text-textMuted" />
                    {:else}
                      <ChevronRight size={13} class="shrink-0 text-textMuted" />
                    {/if}
                    <span class="truncate">
                      {#if file.old_path && (file.status === "renamed" || file.status === "copied")}
                        {file.old_path} → {file.path}
                      {:else}
                        {file.path}
                      {/if}
                    </span>
                  </span>
                  <span class="flex items-center gap-1.5 shrink-0 font-mono text-micro">
                    {#if file.status !== "modified"}
                      <span class="gp-chip" data-tone={statusTone(file.status)} data-testid="turn-file-status">
                        {file.status}
                      </span>
                    {/if}
                    {#if file.binary}
                      <span class="text-textMuted">binary</span>
                    {:else}
                      <span class="text-ok">+{file.additions}</span>
                      <span class="text-danger">−{file.deletions}</span>
                    {/if}
                  </span>
                </button>

                {#if open}
                  <div class="border-t border-border/60 p-1.5" data-testid="turn-file-body">
                    {#if isLoading}
                      <div class="px-1.5 py-2 text-micro text-textMuted">Loading file diff…</div>
                    {:else if errMsg}
                      <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
                        <div>{errMsg}</div>
                        <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadFileDiff(file.path)}>
                          Try again
                        </button>
                      </div>
                    {:else if patchData}
                      <UnifiedPatchView
                        patch={patchData.patch}
                        truncated={patchData.truncated}
                        redacted={patchData.redacted}
                        defaultExpandLimit={1}
                        emptyMessage="No textual diff for this file."
                      />
                    {/if}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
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
          <History size={16} />
          <span>{listData?.entries.length ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
          <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
        </div>
      {:else}
        {#each filtered as entry (entry.id)}
          {@const omitted = totalOmittedFiles(entry.omissions)}
          <button
            type="button"
            class="w-full rounded border border-border/65 bg-background/60 px-2 py-1.5 text-left hover:border-accent/65 transition-colors space-y-1"
            onclick={() => selectTurn(entry)}
          >
            <div class="flex items-start justify-between gap-1.5">
              <span class="text-micro font-medium text-text line-clamp-2">{entry.label || entry.id}</span>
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
