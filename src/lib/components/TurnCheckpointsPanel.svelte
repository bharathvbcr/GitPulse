<script lang="ts">
  import {
    ArrowLeft,
    ChevronDown,
    ChevronRight,
    ExternalLink,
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
    diffTurnCheckpointFile,
    executeTurnRestoreAttempt,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpointFiles,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointFileEntry,
    type TurnCheckpointFileList,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
    type TurnRestoreState,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    onCompare?: (base: string, target: string) => void;
    onRestored?: (result: TurnCheckpointRestore) => void | Promise<void>;
  }

  let { repoPath, onCompare, onRestored }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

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
  let restoreState = $state<TurnRestoreState>({ phase: "idle" });
  let restoreInFlight = $state(false);

  let listGuard: AsyncGuard | null = null;
  let filesGuard: AsyncGuard | null = null;
  let filePatchGuards = new Map<string, AsyncGuard>();

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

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
          resetFileState();
          restoreState = { phase: "idle" };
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

  function requestRestore() {
    if (restoreInFlight) return;
    restoreState = { phase: "confirm" };
  }

  function cancelRestore() {
    if (restoreInFlight) return;
    restoreState = { phase: "idle" };
  }

  async function confirmRestore(force: boolean) {
    if (restoreInFlight || !repoPath || !selected) return;
    const initiatingRepo = repoPath;
    const initiatingRef = selected.ref_name;
    restoreInFlight = true;
    restoreState = { phase: "restoring", forced: force };
    try {
      const next = await executeTurnRestoreAttempt(
        initiatingRepo,
        initiatingRef,
        force,
        (err) => describeError(err, "history"),
        restoreTurnCheckpoint,
      );
      if (repoPath === initiatingRepo && selected?.ref_name === initiatingRef) {
        restoreState = next;
      }
      if (next.phase === "success" && repoPath === initiatingRepo) {
        await onRestored?.(next.result);
        void refresh();
      }
    } finally {
      restoreInFlight = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    restoreState = { phase: "idle" };
    resetFileState();
    if (!hasPrev && entry.parent === null) {
      filesLoading = false;
      return;
    }
    void loadFilesForSelected(hasPrev);
  }

  function backToList() {
    filesGuard?.cancel();
    resetFileState();
    restoreState = { phase: "idle" };
    selected = null;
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
      cancelFilePatchGuards();
    };
  });

  $effect(() => {
    if (!selected) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (restoreState.phase === "confirm" || restoreState.phase === "confirm-dirty") {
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

      <div class="space-y-1">
        <div class="flex flex-wrap items-center gap-1.5">
          {#if onCompare && fileListData}
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              title="Open base..commit in full-width DiffViewer (bypasses sidebar secret redaction)"
              onclick={openInDiffViewer}
            >
              <ExternalLink size={11} />
              <span>Open in DiffViewer</span>
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn text-micro!"
            data-size="sm"
            disabled={restoreInFlight || restoreState.phase === "restoring"}
            onclick={requestRestore}
          >
            <RotateCcw size={11} />
            <span>Restore checkpoint</span>
          </button>
        </div>
        {#if onCompare && fileListData}
          <div class="text-micro text-textMuted">
            Full-width DiffViewer compare mode shows raw Git diffs without sidebar secret redaction.
          </div>
        {/if}
      </div>

      {#if restoreState.phase === "confirm"}
        <div
          class="rounded border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro space-y-1.5"
          role="alertdialog"
          aria-label="Confirm checkpoint restore"
        >
          <div class="font-medium text-text">Restore tracked files to this checkpoint?</div>
          <div class="text-textMuted">
            Keeps <code>HEAD</code> on its current branch and records an undoable op snapshot before changing files.
          </div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              onclick={() => void confirmRestore(false)}
            >
              Confirm restore
            </button>
            <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={cancelRestore}>
              Cancel
            </button>
          </div>
        </div>
      {:else if restoreState.phase === "restoring"}
        <div class="rounded border border-border/65 px-2.5 py-2 text-micro text-textMuted">
          Restoring checkpoint…
        </div>
      {:else if restoreState.phase === "confirm-dirty"}
        <div
          class="rounded border border-danger/65 bg-danger/10 px-2.5 py-2 text-micro space-y-1.5"
          role="alertdialog"
          aria-label="Confirm force restore over uncommitted changes"
        >
          <div class="font-medium text-text">Uncommitted changes detected</div>
          <div class="text-textMuted">{restoreState.message}</div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-tone="danger"
              onclick={() => void confirmRestore(true)}
            >
              Force overwrite &amp; restore
            </button>
            <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={cancelRestore}>
              Cancel
            </button>
          </div>
        </div>
      {:else if restoreState.phase === "success"}
        <div class="rounded border border-ok/35 bg-ok/10 px-2.5 py-2 text-micro space-y-1" role="status">
          <div class="font-medium text-text">Checkpoint restored</div>
          <div class="text-textMuted break-all">
            Undo snapshot: <code class="font-mono">{restoreState.result.op_snapshot_ref}</code>
          </div>
        </div>
      {:else if restoreState.phase === "error"}
        <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
          <div>{restoreState.message}</div>
          <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={cancelRestore}>
            Dismiss
          </button>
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
        <div class="rounded border border-border/65 px-2.5 py-2 text-micro text-textMuted">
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
              <Filter size={11} class="shrink-0 text-textMuted" />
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
                        truncated={patchState.diff.truncated}
                        redacted={patchState.diff.redacted}
                        defaultExpandLimit={1}
                        emptyMessage="No textual diff recorded for this file."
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
