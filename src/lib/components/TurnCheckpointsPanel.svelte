<script lang="ts">
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    ArrowLeft,
    Filter,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
    X,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { formatError } from "../ui/formatError";
  import { shortHash } from "../format";
  import { repoStore } from "../stores/repoStore";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointsEnabled,
    turnCheckpointsStore,
  } from "../stores/turnCheckpointsStore";
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    undoTurnCheckpointRestore,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
  }

  let { repoPath }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let toggleBusy = $state(false);
  let toggleError = $state<string | null>(null);

  let confirmRestoreOpen = $state(false);
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);
  let dirtyRefusal = $state(false);
  let forceOverwrite = $state(false);

  let lastRestore = $state<TurnCheckpointRestore | null>(null);
  let undoing = $state(false);
  let undoError = $state<string | null>(null);
  let undoNotice = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const captureEnabled = $derived($turnCheckpointsStore.enabled);
  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function resetRestoreConfirm() {
    confirmRestoreOpen = false;
    restoreError = null;
    dirtyRefusal = false;
    forceOverwrite = false;
  }

  async function toggleCapture(next: boolean) {
    if (next === captureEnabled || toggleBusy) return;
    toggleBusy = true;
    toggleError = null;
    try {
      await setTurnCheckpointsEnabled(next);
    } catch (err) {
      toggleError = formatError(err, "turn-checkpoints");
    } finally {
      toggleBusy = false;
    }
  }

  function openRestoreConfirm() {
    if (!selected || restoring) return;
    confirmRestoreOpen = true;
    restoreError = null;
    dirtyRefusal = false;
    forceOverwrite = false;
  }

  function cancelRestoreConfirm() {
    if (restoring) return;
    resetRestoreConfirm();
  }

  async function confirmRestore() {
    if (!repoPath || !selected || restoring) return;
    const targetRepo = repoPath;
    const checkpointRef = selected.ref_name;
    restoring = true;
    restoreError = null;
    undoNotice = null;
    undoError = null;
    try {
      const result = await restoreTurnCheckpoint(targetRepo, checkpointRef, {
        force: forceOverwrite,
      });
      if (repoPath !== targetRepo) return;
      lastRestore = result;
      resetRestoreConfirm();
      await repoStore.refresh(targetRepo);
      void refresh();
    } catch (err) {
      if (repoPath !== targetRepo) return;
      const message = formatError(err, "turn-checkpoints");
      restoreError = message;
      if (isDirtyWorktreeError(message)) {
        dirtyRefusal = true;
      }
    } finally {
      restoring = false;
    }
  }

  async function handleUndoRestore() {
    if (!repoPath || !lastRestore || undoing) return;
    const targetRepo = repoPath;
    const seq = lastRestore.op_snapshot_seq;
    undoing = true;
    undoError = null;
    try {
      const outcome = await undoTurnCheckpointRestore(targetRepo, seq);
      if (repoPath !== targetRepo) return;
      lastRestore = null;
      undoNotice = `Undid restore using op snapshot #${outcome.seq}.`;
      await repoStore.refresh(targetRepo);
      void refresh();
    } catch (err) {
      if (repoPath !== targetRepo) return;
      undoError = formatError(err, "turn-checkpoints");
    } finally {
      undoing = false;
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
          diffData = null;
          resetRestoreConfirm();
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
    resetRestoreConfirm();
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
    resetRestoreConfirm();
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  onMount(() => {
    void loadTurnCheckpointSettings();
  });

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
    lastRestore = null;
    undoError = null;
    undoNotice = null;
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    if (!selected) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (confirmRestoreOpen) {
          cancelRestoreConfirm();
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
  <div
    class="shrink-0 bg-background/40 px-2.5 py-1.5 space-y-1"
    data-testid="turn-checkpoints-capture-row"
  >
    <div class="flex items-center justify-between gap-2">
      <span class="text-micro font-medium text-textMuted">Capture turn checkpoints</span>
      <Toggle
        ariaLabel="Capture turn checkpoints"
        checked={captureEnabled}
        disabled={toggleBusy}
        onchange={(next) => void toggleCapture(next)}
      />
    </div>
    {#if toggleError}
      <div class="text-micro text-danger" role="alert" data-testid="turn-checkpoints-toggle-error">
        {toggleError}
      </div>
    {/if}
  </div>

  {#if lastRestore}
    <div
      class="shrink-0 mx-2 mt-2 rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro space-y-1.5"
      role="status"
      data-testid="turn-restore-banner"
    >
      <div class="flex items-start justify-between gap-1.5">
        <div class="min-w-0">
          <div class="font-medium text-textPrimary">
            Restored {shortHash(lastRestore.commit)}
            {#if lastRestore.branch}on <span class="font-mono">{lastRestore.branch}</span>{/if}
          </div>
          <div class="font-mono text-textMuted">
            Op snapshot #{lastRestore.op_snapshot_seq}
          </div>
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          aria-label="Dismiss restore banner"
          onclick={() => {
            lastRestore = null;
            undoError = null;
          }}
        >
          <X size={11} />
        </button>
      </div>
      {#if undoError}
        <div class="flex items-start gap-1 text-danger" role="alert" data-testid="turn-undo-error">
          <AlertTriangle size={12} class="shrink-0 mt-px" />
          <span>{undoError}</span>
        </div>
      {/if}
      <div class="flex items-center justify-end">
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          disabled={undoing}
          onclick={() => void handleUndoRestore()}
          data-testid="turn-undo-restore-btn"
        >
          <RotateCcw size={11} />
          <span>{undoing ? "Undoing…" : "Undo restore"}</span>
        </button>
      </div>
    </div>
  {:else if undoNotice}
    <div
      class="shrink-0 mx-2 mt-2 rounded border border-border/65 bg-background/60 px-2 py-1.5 text-micro flex items-center justify-between gap-1.5"
      role="status"
      data-testid="turn-undo-notice"
    >
      <span class="text-textMuted">{undoNotice}</span>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Dismiss undo notice"
        onclick={() => (undoNotice = null)}
      >
        <X size={11} />
      </button>
    </div>
  {/if}

  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else if selected}
    <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5">
      <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
        <ArrowLeft size={11} />
        <span>Turns</span>
      </button>
      <span class="font-mono text-micro text-textMuted truncate">
        {#if diffData}
          {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
        {:else}
          {shortHash(selected.commit)}
        {/if}
      </span>
      <button
        type="button"
        class="gp-btn shrink-0 text-micro!"
        data-variant="primary"
        data-size="sm"
        disabled={restoring}
        onclick={openRestoreConfirm}
        data-testid="turn-restore-btn"
      >
        Restore turn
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

      {#if confirmRestoreOpen}
        <div
          class="rounded border border-warn/35 bg-warn/10 p-2 space-y-2 text-micro"
          data-testid="turn-restore-confirm"
        >
          <p class="text-textPrimary leading-snug">
            Tracked files and index will revert to this turn. HEAD stays attached to
            {selected.branch ? ` ${selected.branch}` : " the current branch"}.
          </p>
          {#if restoreError}
            <div
              class="flex items-start gap-1.5 text-warn leading-snug"
              role="alert"
              data-testid="turn-restore-error"
            >
              <AlertTriangle size={13} class="shrink-0 mt-px" />
              <span>{restoreError}</span>
            </div>
          {/if}
          {#if dirtyRefusal}
            <Checkbox
              label="Overwrite uncommitted changes"
              checked={forceOverwrite}
              disabled={restoring}
              testId="turn-restore-force"
              onchange={(next) => (forceOverwrite = next)}
            />
          {/if}
          <div class="flex items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={restoring}
              onclick={cancelRestoreConfirm}
              data-testid="turn-restore-cancel"
            >
              Cancel
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-variant="primary"
              data-size="sm"
              disabled={restoring || (dirtyRefusal && !forceOverwrite)}
              onclick={() => void confirmRestore()}
              data-testid="turn-restore-confirm-btn"
            >
              {restoring ? "Restoring…" : "Confirm restore"}
            </button>
          </div>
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
          {#if listData?.entries.length}
            <span>No turns match filter.</span>
          {:else if !captureEnabled}
            <span>Turn checkpoint capture is off.</span>
            <span class="opacity-75">Turn on Capture turn checkpoints above to record agent turns under <code>refs/gitpulse/turns/</code>.</span>
          {:else}
            <span>No turn checkpoints recorded yet.</span>
            <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
          {/if}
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
