<script lang="ts">
  import {
    AlertTriangle,
    ArrowLeft,
    CheckCircle2,
    Filter,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { hostPlatform } from "../stores/platformStore";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import Checkbox from "./Checkbox.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeError,
    listTurnCheckpoints,
    loadTurnCheckpointSettings,
    restoreTurnCheckpoint,
    setTurnCheckpointEnabled,
    totalOmittedFiles,
    turnCheckpointSettingsStore,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    /**
     * `"rail"` renders the compact single-column drill-down used in the Diff rail.
     * `"split"` renders the two-pane master-detail browser used in Agents → Checkpoints.
     */
    layout?: "rail" | "split";
  }

  let { repoPath, layout = "rail" }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let enablingCapture = $state(false);
  let enableError = $state<string | null>(null);
  let captureActivatedNotice = $state(false);

  let confirmRestoreOpen = $state(false);
  let restoring = $state(false);
  let dirtyTreeRequired = $state(false);
  let forceOverwriteChecked = $state(false);
  let restoreError = $state<string | null>(null);
  let lastRestore = $state<TurnCheckpointRestore | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const isMac = $derived($hostPlatform.os === "macos");
  const checkpointSettings = $derived($turnCheckpointSettingsStore);
  const captureEnabled = $derived(isMac && checkpointSettings.enabled);
  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function resetRestorePrompt() {
    confirmRestoreOpen = false;
    restoring = false;
    dirtyTreeRequired = false;
    forceOverwriteChecked = false;
    restoreError = null;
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
          resetRestorePrompt();
        }
        if (layout === "split" && !selected && next.entries.length > 0) {
          selectTurn(next.entries[0]);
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
    resetRestorePrompt();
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
    resetRestorePrompt();
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  async function enableTurnCheckpoints() {
    if (!isMac || enablingCapture) return;
    enablingCapture = true;
    enableError = null;
    try {
      const saved = await setTurnCheckpointEnabled(true);
      captureActivatedNotice = saved.enabled;
    } catch (err) {
      enableError = describeError(err, "settings");
    } finally {
      enablingCapture = false;
    }
  }

  function openRestoreConfirm() {
    if (!selected || restoring) return;
    confirmRestoreOpen = true;
    dirtyTreeRequired = false;
    forceOverwriteChecked = false;
    restoreError = null;
  }

  async function executeRestore(force: boolean) {
    if (!repoPath || !selected || restoring) return;
    if (force && !forceOverwriteChecked) return;
    restoring = true;
    restoreError = null;
    const targetRepo = repoPath;
    const targetRef = selected.ref_name;
    try {
      const restored = await restoreTurnCheckpoint(targetRepo, targetRef, { force });
      lastRestore = restored;
      resetRestorePrompt();
      toastStore.success(
        `Checkpoint restored. Undo snapshot saved at ${restored.op_snapshot_ref}.`,
      );
      await Promise.all([repoStore.refresh(targetRepo), refresh()]);
      if (selected) {
        void loadDiffForSelected(againstPrevious);
      }
    } catch (err) {
      if (!force && isDirtyWorktreeError(err)) {
        dirtyTreeRequired = true;
        forceOverwriteChecked = false;
        restoreError = null;
      } else {
        restoreError = describeError(err, "restore");
      }
    } finally {
      restoring = false;
    }
  }

  $effect(() => {
    if (!isMac) return;
    if (!checkpointSettings.loaded && !checkpointSettings.loading) {
      void loadTurnCheckpointSettings().catch(() => {});
    }
  });

  $effect(() => {
    void repoPath;
    backToList();
    lastRestore = null;
    listData = null;
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    if (!selected && !confirmRestoreOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (confirmRestoreOpen) {
        event.preventDefault();
        event.stopPropagation();
        resetRestorePrompt();
        return;
      }
      if (layout === "rail" && selected) {
        event.preventDefault();
        event.stopPropagation();
        backToList();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
</script>

{#snippet checkpointList()}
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
          <span>No checkpoints match your filter.</span>
        {:else if !isMac}
          <span class="font-medium text-text">No turn checkpoints recorded yet.</span>
          <span class="max-w-xs opacity-85">
            Automatic turn checkpoint capture is available on macOS only.
          </span>
        {:else if !captureEnabled}
          <span class="font-medium text-text">Turn checkpoints are off.</span>
          <span class="max-w-xs opacity-85">
            Save automatic snapshots of your working tree at each agent turn boundary so you can inspect diffs and
            restore earlier states.
          </span>
          <button
            type="button"
            class="gp-btn mt-1"
            data-size="sm"
            data-tone="accent"
            data-testid="enable-turn-checkpoints-btn"
            disabled={enablingCapture}
            onclick={() => void enableTurnCheckpoints()}
          >
            {enablingCapture ? "Enabling…" : "Enable turn checkpoints"}
          </button>
          {#if enableError}
            <div class="text-danger text-micro" role="alert">{enableError}</div>
          {/if}
        {:else}
          <span class="font-medium text-text">No turn checkpoints recorded yet.</span>
          <span class="max-w-xs opacity-85">
            {#if captureActivatedNotice}
              macOS turn capture is active. Snapshots will appear here automatically after your next agent turn.
            {:else}
              Snapshots will appear here automatically after your next agent turn.
            {/if}
          </span>
        {/if}
      </div>
    {:else}
      {#each filtered as entry (entry.id)}
        {@const omitted = totalOmittedFiles(entry.omissions)}
        {@const isSelected = selected?.id === entry.id}
        <button
          type="button"
          class="w-full rounded border px-2 py-1.5 text-left transition-colors space-y-1 {isSelected
            ? 'border-accent bg-accent/10'
            : 'border-border/65 bg-background/60 hover:border-accent/65'}"
          aria-current={isSelected ? "true" : undefined}
          data-testid="turn-checkpoint-item"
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
{/snippet}

{#snippet checkpointDetail()}
  {#if selected}
    <div class="shrink-0 flex items-center justify-between gap-2 px-2.5 py-1.5">
      <div class="flex items-center gap-2 min-w-0">
        {#if layout === "rail"}
          <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
            <ArrowLeft size={11} />
            <span>Turns</span>
          </button>
        {/if}
        <span class="font-mono text-micro text-textMuted truncate">
          {#if diffData}
            {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
          {:else}
            {shortHash(selected.commit)}
          {/if}
        </span>
      </div>
      <button
        type="button"
        class="gp-btn shrink-0 inline-flex items-center gap-1"
        data-size="sm"
        data-testid="checkpoint-restore-btn"
        disabled={restoring || confirmRestoreOpen}
        onclick={openRestoreConfirm}
      >
        <RotateCcw size={11} />
        <span>Restore checkpoint</span>
      </button>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2.5 space-y-2.5">
      {#if lastRestore}
        <div
          class="gp-notice flex items-start justify-between gap-2"
          data-tone="ok"
          role="status"
          data-testid="checkpoint-restore-notice"
        >
          <div class="flex items-start gap-1.5 min-w-0">
            <CheckCircle2 size={13} class="text-ok shrink-0 mt-0.5" />
            <div class="text-micro space-y-0.5 min-w-0">
              <div class="font-medium text-text">Checkpoint restored.</div>
              <div class="text-textMuted break-all">
                Pre-restore undo snapshot saved at <code>{lastRestore.op_snapshot_ref}</code>.
              </div>
            </div>
          </div>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            onclick={() => (lastRestore = null)}
          >
            Dismiss
          </button>
        </div>
      {/if}

      {#if confirmRestoreOpen}
        <div
          class="rounded border border-warn/35 bg-warn/10 p-2.5 space-y-2 text-micro"
          data-testid="checkpoint-restore-confirm"
        >
          {#if dirtyTreeRequired}
            <div class="flex items-start gap-1.5" data-testid="checkpoint-restore-dirty-warning">
              <AlertTriangle size={13} class="text-warn shrink-0 mt-0.5" />
              <div class="space-y-1">
                <div class="font-medium text-text">Working tree has uncommitted changes</div>
                <p class="text-textMuted leading-snug">
                  Restoring this checkpoint will overwrite your uncommitted local edits. Waylode will still save an
                  automatic undo snapshot under <code>refs/gitpulse/ops/</code> before changing files.
                </p>
              </div>
            </div>
            <Checkbox
              label="Overwrite uncommitted changes and restore anyway"
              checked={forceOverwriteChecked}
              disabled={restoring}
              testId="checkpoint-restore-force-checkbox"
              onchange={(next) => (forceOverwriteChecked = next)}
            />
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-tone="danger"
                data-testid="checkpoint-restore-force-submit"
                disabled={restoring || !forceOverwriteChecked}
                onclick={() => void executeRestore(true)}
              >
                {restoring ? "Restoring…" : "Overwrite and restore"}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="checkpoint-restore-cancel"
                disabled={restoring}
                onclick={resetRestorePrompt}
              >
                Cancel
              </button>
            </div>
          {:else}
            <div class="space-y-1">
              <div class="font-medium text-text">Restore working tree to this checkpoint?</div>
              <p class="text-textMuted leading-snug">
                Tracked files and the index will be reset to <code>{shortHash(selected.commit)}</code> while keeping
                <code>HEAD</code> on its current branch. An automatic pre-restore undo snapshot will be saved under
                <code>refs/gitpulse/ops/</code>.
              </p>
              {#if totalOmittedFiles(selected.omissions) > 0 || selected.omissions.wholesale}
                <p class="text-warn leading-snug">
                  This checkpoint omitted some files (see omissions below); omitted files will not be restored.
                </p>
              {/if}
            </div>
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-tone="accent"
                data-testid="checkpoint-restore-submit"
                disabled={restoring}
                onclick={() => void executeRestore(false)}
              >
                {restoring ? "Restoring…" : "Confirm restore"}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="checkpoint-restore-cancel"
                disabled={restoring}
                onclick={resetRestorePrompt}
              >
                Cancel
              </button>
            </div>
          {/if}
          {#if restoreError}
            <div class="gp-notice" data-tone="danger" role="alert" data-testid="checkpoint-restore-error">
              {restoreError}
            </div>
          {/if}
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
        <div
          class="rounded border border-warn/35 bg-warn/10 px-2 py-1.5 text-micro space-y-0.5"
          data-testid="checkpoint-omissions"
        >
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
    <div class="flex flex-1 flex-col items-center justify-center gap-1.5 p-6 text-center text-micro text-textMuted">
      <History size={18} />
      <span>Select a checkpoint to inspect its diff and restore.</span>
    </div>
  {/if}
{/snippet}

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta" data-testid="turn-checkpoints-panel" data-layout={layout}>
  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else if layout === "split"}
    <div class="flex flex-1 min-h-0 min-w-0 gap-2 p-2 overflow-hidden">
      <div class="w-80 shrink-0 rounded-lg bg-surface/40 flex flex-col min-h-0 overflow-hidden" data-testid="checkpoints-master">
        {@render checkpointList()}
      </div>
      <div class="flex-1 min-w-0 rounded-lg bg-surface/20 flex flex-col min-h-0 overflow-hidden" data-testid="checkpoints-detail">
        {@render checkpointDetail()}
      </div>
    </div>
  {:else if selected}
    {@render checkpointDetail()}
  {:else}
    {@render checkpointList()}
  {/if}
</div>
