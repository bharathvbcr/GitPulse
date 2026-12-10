<script lang="ts">
  import {
    ArrowLeft,
    CheckCircle2,
    Filter,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
    Undo2,
    X,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointEnabled,
    turnCheckpointSettingsStore,
  } from "../stores/turnCheckpointSettingsStore";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import Toggle from "./Toggle.svelte";
  import TurnRestoreDialog from "./TurnRestoreDialog.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import { buildTurnRestoreUndoPlan, type OpSnapshotUndoSource } from "../diff/turnRestoreDialog";

  interface Props {
    repoPath: string | null;
  }

  let { repoPath }: Props = $props();

  interface OpSnapshotListPayload {
    entries: OpSnapshotUndoSource[];
  }

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let restoreTarget = $state<TurnCheckpointSummary | null>(null);
  let restoreNotice = $state<{
    label: string;
    opSnapshotSeq: number;
    undone: boolean;
  } | null>(null);
  let undoing = $state(false);
  let undoError = $state<string | null>(null);
  let toggleError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const captureSettings = $derived($turnCheckpointSettingsStore);
  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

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

  async function toggleCapture(next: boolean) {
    if (captureSettings.saving) return;
    toggleError = null;
    try {
      await setTurnCheckpointEnabled(next);
    } catch (err) {
      toggleError = describeError(err, "history");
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

  function openRestoreDialog(entry: TurnCheckpointSummary) {
    restoreTarget = entry;
  }

  async function handleRestored(result: TurnCheckpointRestore, checkpoint: TurnCheckpointSummary) {
    const activeRepo = repoPath;
    restoreTarget = null;
    undoError = null;
    restoreNotice = {
      label: checkpoint.label || checkpoint.id,
      opSnapshotSeq: result.op_snapshot_seq,
      undone: false,
    };
    if (!activeRepo) return;
    await Promise.all([repoStore.refresh(activeRepo), refresh()]);
  }

  async function undoRestore() {
    const activeRepo = repoPath;
    const notice = restoreNotice;
    if (!activeRepo || !notice || notice.undone || undoing) return;
    undoing = true;
    undoError = null;
    try {
      const list = await invoke<OpSnapshotListPayload>("cmd_list_op_snapshots", {
        repoPath: activeRepo,
        limit: 25,
      });
      const snapshot = list.entries.find((entry) => entry.seq === notice.opSnapshotSeq);
      if (!snapshot) {
        undoError = `Recovery snapshot #${notice.opSnapshotSeq} is no longer available.`;
        return;
      }
      const plan = buildTurnRestoreUndoPlan(snapshot);
      await invoke("cmd_undo_op_snapshot", { repoPath: activeRepo, plan });
      if (repoPath !== activeRepo) return;
      restoreNotice = { ...notice, undone: true };
      await Promise.all([repoStore.refresh(activeRepo), refresh()]);
    } catch (err) {
      if (repoPath === activeRepo) {
        undoError = describeError(err, "history");
      }
    } finally {
      undoing = false;
    }
  }

  $effect(() => {
    void repoPath;
    backToList();
    restoreTarget = null;
    restoreNotice = null;
    undoError = null;
    listData = null;
    void loadTurnCheckpointSettings();
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    if (!selected || restoreTarget) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        backToList();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta">
  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else}
    {#if restoreNotice}
      <div
        class="shrink-0 mx-2 mt-1.5 rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro space-y-1"
        role="status"
        data-testid="turn-restore-status-notice"
      >
        <div class="flex items-start justify-between gap-1.5">
          <div class="flex items-start gap-1.5 min-w-0 text-text">
            <CheckCircle2 size={12} class="text-ok shrink-0 mt-0.5" />
            <span class="break-words">
              {#if restoreNotice.undone}
                Undid restore of <span class="font-medium">{restoreNotice.label}</span> (snapshot #{restoreNotice.opSnapshotSeq}).
              {:else}
                Restored <span class="font-medium">{restoreNotice.label}</span> (snapshot #{restoreNotice.opSnapshotSeq}).
              {/if}
            </span>
          </div>
          <button
            type="button"
            class="gp-icon-btn shrink-0"
            aria-label="Dismiss restore notice"
            onclick={() => {
              restoreNotice = null;
              undoError = null;
            }}
          >
            <X size={11} />
          </button>
        </div>
        {#if !restoreNotice.undone}
          <div class="flex items-center gap-1.5 pl-4">
            <button
              type="button"
              class="gp-btn text-micro! inline-flex items-center gap-1"
              data-size="sm"
              disabled={undoing}
              data-testid="turn-restore-undo-btn"
              onclick={() => void undoRestore()}
            >
              <Undo2 size={11} />
              <span>{undoing ? "Undoing…" : "Undo restore"}</span>
            </button>
          </div>
        {/if}
        {#if undoError}
          <div class="pl-4 text-danger" role="alert">{undoError}</div>
        {/if}
      </div>
    {/if}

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
            class="gp-btn text-micro! inline-flex items-center gap-1 shrink-0"
            data-size="sm"
            data-testid="turn-detail-restore-btn"
            onclick={() => selected && openRestoreDialog(selected)}
          >
            <RotateCcw size={11} />
            <span>Restore</span>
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

      {#if captureSettings.loaded && !captureSettings.enabled && (listData?.entries.length ?? 0) > 0}
        <div
          class="shrink-0 mx-1.5 mb-1 rounded border border-border/65 bg-surface/60 px-2 py-1.5 flex items-center justify-between gap-2 text-micro"
          data-testid="turn-capture-off-banner"
        >
          <span class="text-textMuted">Capture turn checkpoints is off</span>
          <Toggle
            ariaLabel="Enable turn checkpoint capture"
            checked={captureSettings.enabled}
            disabled={captureSettings.saving}
            onchange={(next) => void toggleCapture(next)}
          />
        </div>
      {/if}

      {#if toggleError}
        <div class="shrink-0 mx-1.5 mb-1 text-micro text-danger" role="alert">{toggleError}</div>
      {/if}

      <div class="flex-1 min-h-0 overflow-y-auto p-1.5 space-y-1">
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
            <span>{listData?.entries.length ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
            {#if !listData?.entries.length && captureSettings.loaded && !captureSettings.enabled}
              <div
                class="w-full rounded border border-border bg-surface/60 px-2.5 py-2 text-left space-y-1.5"
                data-testid="turn-capture-empty-banner"
              >
                <div class="flex items-center justify-between gap-2">
                  <span class="font-medium text-text">Capture turn checkpoints</span>
                  <Toggle
                    ariaLabel="Enable turn checkpoint capture"
                    checked={captureSettings.enabled}
                    disabled={captureSettings.saving}
                    onchange={(next) => void toggleCapture(next)}
                  />
                </div>
                <p class="text-textMuted leading-snug">
                  Turn checkpoints are off. Enable capture to snapshot your working tree at each agent turn boundary.
                </p>
              </div>
            {:else}
              <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
            {/if}
          </div>
        {:else}
          {#each filtered as entry (entry.id)}
            {@const omitted = totalOmittedFiles(entry.omissions)}
            <div class="w-full rounded border border-border/65 bg-background/60 hover:border-accent/65 transition-colors flex items-center gap-1 pr-1.5">
              <button
                type="button"
                class="flex-1 min-w-0 px-2 py-1.5 text-left space-y-1"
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
              <button
                type="button"
                class="gp-btn text-micro! shrink-0"
                data-size="sm"
                aria-label="Restore {entry.label || entry.id}"
                data-testid="turn-row-restore-btn"
                onclick={() => openRestoreDialog(entry)}
              >
                Restore
              </button>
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

    {#if restoreTarget}
      <TurnRestoreDialog
        {repoPath}
        checkpoint={restoreTarget}
        onClose={() => (restoreTarget = null)}
        onRestored={(result, checkpoint) => void handleRestored(result, checkpoint)}
      />
    {/if}
  {/if}
</div>
