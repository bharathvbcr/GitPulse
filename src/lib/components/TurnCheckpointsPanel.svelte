<script lang="ts">
  import { ArrowLeft, Filter, History, RefreshCw, RotateCcw, ShieldAlert } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { formatError } from "../ui/formatError";
  import { copyText } from "../desktop/clipboard";
  import { shortHash } from "../format";
  import { hostPlatform } from "../stores/platformStore";
  import { toastStore } from "../stores/toastStore";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeRestoreError,
    listTurnCheckpoints,
    loadTurnCheckpointSettings,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    turnCheckpointSettingsStore,
    updateTurnCheckpointSettings,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  type RestorePhase = "idle" | "confirm" | "dirty";

  interface Props {
    repoPath: string | null;
    onRestored?: (result: TurnCheckpointRestore) => void | Promise<void>;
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

  let enabling = $state(false);
  let enableError = $state<string | null>(null);

  let restorePhase = $state<RestorePhase>("idle");
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);
  let lastRestored = $state<TurnCheckpointRestore | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const isMacos = $derived($hostPlatform.os === "macos");
  const checkpointsEnabled = $derived($turnCheckpointSettingsStore.enabled);
  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

  function resetRestoreState() {
    restorePhase = "idle";
    restoring = false;
    restoreError = null;
    lastRestored = null;
  }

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
          resetRestoreState();
        }
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function enableCheckpoints() {
    if (enabling) return;
    enabling = true;
    enableError = null;
    try {
      await updateTurnCheckpointSettings(true);
      await refresh();
    } catch (err) {
      enableError = formatError(err);
    } finally {
      enabling = false;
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
    resetRestoreState();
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
    resetRestoreState();
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function requestRestore() {
    if (!selected || restoring) return;
    restoreError = null;
    lastRestored = null;
    restorePhase = "confirm";
  }

  function cancelRestore() {
    if (restoring) return;
    restorePhase = "idle";
    restoreError = null;
  }

  async function runRestore(force: boolean) {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    restoreError = null;
    try {
      const result = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force });
      restorePhase = "idle";
      lastRestored = result;
      toastStore.add({
        kind: "success",
        message: `Restored turn checkpoint. Undo snapshot saved at ${result.op_snapshot_ref}.`,
        action: {
          label: "Copy ref",
          onClick: () => {
            void copyText(result.op_snapshot_ref);
          },
        },
      });
      await onRestored?.(result);
      void refresh();
    } catch (err) {
      if (!force && isDirtyWorktreeRestoreError(err)) {
        restorePhase = "dirty";
      } else {
        restorePhase = "idle";
        restoreError = describeError(err, "history");
      }
    } finally {
      restoring = false;
    }
  }

  $effect(() => {
    if (isMacos && !$turnCheckpointSettingsStore.loaded) {
      void loadTurnCheckpointSettings().catch(() => {
        // Keep default off state if tools.json cannot be read.
      });
    }
  });

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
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
        if (restorePhase !== "idle" && !restoring) {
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
    <div class="shrink-0 flex items-center justify-between gap-1 px-2 py-1.5 min-w-0">
      <button type="button" class="gp-btn text-micro! shrink-0" data-size="sm" onclick={backToList}>
        <ArrowLeft size={11} />
        <span>Turns</span>
      </button>
      <span class="font-mono text-micro text-textMuted truncate min-w-0">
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
        disabled={restoring || restorePhase !== "idle"}
        data-testid="turn-checkpoint-restore-btn"
        title="Restore working tree to this turn checkpoint"
        onclick={requestRestore}
      >
        <RotateCcw size={11} />
        <span>Restore</span>
      </button>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
      {#if restorePhase === "confirm"}
        <div
          class="rounded border border-accent/35 bg-accent/10 px-2 py-1.5 text-micro space-y-1.5 min-w-0"
          data-testid="turn-checkpoint-restore-confirm"
        >
          <div class="font-medium text-text break-words">Restore working tree to this turn?</div>
          <div class="text-textMuted break-words">
            Waylode saves a pre-restore undo snapshot before updating tracked files.
          </div>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-tone="primary"
              disabled={restoring}
              data-testid="turn-checkpoint-confirm-btn"
              onclick={() => void runRestore(false)}
            >
              {restoring ? "Restoring…" : "Confirm restore"}
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={restoring}
              onclick={cancelRestore}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else if restorePhase === "dirty"}
        <div
          class="rounded border border-warn/35 bg-warn/10 px-2 py-1.5 text-micro space-y-1.5 min-w-0"
          data-testid="turn-checkpoint-restore-dirty"
          role="alert"
        >
          <div class="flex items-center gap-1 font-medium text-text">
            <ShieldAlert size={12} class="text-warn shrink-0" />
            <span>Uncommitted changes detected</span>
          </div>
          <div class="text-textMuted break-words">
            Restoring will overwrite your uncommitted tracked changes. Waylode still records a pre-restore undo snapshot
            first.
          </div>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-tone="danger"
              disabled={restoring}
              data-testid="turn-checkpoint-force-btn"
              onclick={() => void runRestore(true)}
            >
              {restoring ? "Restoring…" : "Overwrite & restore"}
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={restoring}
              onclick={cancelRestore}
            >
              Cancel
            </button>
          </div>
        </div>
      {/if}

      {#if restoreError}
        <div class="gp-notice space-y-1.5 break-words" data-tone="danger" role="alert" data-testid="turn-checkpoint-restore-error">
          <div>{restoreError}</div>
          <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={() => (restoreError = null)}>
            Dismiss
          </button>
        </div>
      {/if}

      {#if lastRestored}
        <div
          class="rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro space-y-0.5 min-w-0"
          data-testid="turn-checkpoint-restore-success"
        >
          <div class="font-medium text-text">Working tree restored</div>
          <div class="text-textMuted break-all">
            Undo snapshot: <code class="font-mono">{lastRestored.op_snapshot_ref}</code>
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
        <div
          class="flex flex-col items-center justify-center gap-2 p-4 text-center text-micro text-textMuted"
          data-testid="turn-checkpoints-empty"
        >
          <History size={16} />
          {#if listData?.entries.length}
            <span>No turns match filter.</span>
          {:else if !isMacos}
            <span class="font-medium text-text">No turn checkpoints recorded yet.</span>
            <span class="opacity-80">Automatic agent turn snapshots are available on macOS.</span>
          {:else if !checkpointsEnabled}
            <span class="font-medium text-text">Turn checkpoints are off.</span>
            <span class="opacity-80">
              Capture snapshots at each agent turn so you can inspect diffs and restore earlier states.
            </span>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-tone="primary"
              disabled={enabling}
              data-testid="enable-turn-checkpoints-btn"
              onclick={() => void enableCheckpoints()}
            >
              {enabling ? "Enabling…" : "Enable turn checkpoints"}
            </button>
            {#if enableError}
              <div class="text-danger break-words" role="alert" data-testid="enable-turn-checkpoints-error">
                {enableError}
              </div>
            {/if}
          {:else}
            <span class="font-medium text-text">No turn checkpoints recorded yet.</span>
            <span class="opacity-80">
              Snapshots will appear here automatically after an agent completes a turn.
            </span>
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
