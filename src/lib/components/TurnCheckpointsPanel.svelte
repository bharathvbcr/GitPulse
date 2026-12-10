<script lang="ts">
  import { ArrowLeft, Funnel, Maximize2, RotateCcwClock, RefreshCw, RotateCcw, ShieldAlert } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { invoke } from "../ipc/invoke";
  import { toastStore } from "../stores/toastStore";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { askConfirm } from "../stores/modalStore";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    executeTurnCheckpointRestore,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    onOpenTimeline?: (turnId?: string) => void;
  }

  let { repoPath, onOpenTimeline }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");
  let checkpointsEnabled = $state<boolean | null>(null);
  let enabling = $state(false);
  let enableError = $state<string | null>(null);

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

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
      const [next, settings] = await Promise.all([
        listTurnCheckpoints(repoPath, 60),
        getTurnCheckpointSettings().catch(() => null),
      ]);
      if (guard.isLive()) {
        listData = next;
        if (settings !== null) {
          checkpointsEnabled = Boolean(settings.enabled);
        }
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
    restoreError = null;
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
    restoreError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  async function loadCheckpointFileLines(filePath: string): Promise<readonly string[] | null> {
    if (!repoPath || !diffData?.commit) return null;
    try {
      const raw = await invoke<string>("cmd_get_file_content", {
        repoPath,
        filePath,
        commitId: diffData.commit,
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
  {:else if selected}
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
          repoPath={repoPath}
          truncated={diffData.truncated}
          redacted={diffData.redacted}
          defaultExpandLimit={4}
          emptyMessage="No textual diff recorded for this turn."
          loadFileLines={loadCheckpointFileLines}
        />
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
