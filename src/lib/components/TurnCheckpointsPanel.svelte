<script lang="ts">
  import { ArrowLeft, CheckCircle2, Filter, History, RefreshCw, ShieldAlert } from "@lucide/svelte";
  import { onDestroy, onMount } from "svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import Toggle from "./Toggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeRestoreError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointCaptureEnabled,
    turnCheckpointSettingsStore,
  } from "../stores/turnCheckpointSettingsStore";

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

  let restoring = $state(false);
  let confirmDirtyRestore = $state(false);
  let restoreError = $state<string | null>(null);
  let restoreSuccess = $state<TurnCheckpointRestore | null>(null);
  let captureError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let restoreGuard: AsyncGuard | null = null;
  let lastRepoPath: string | null | undefined = undefined;

  const captureState = $derived($turnCheckpointSettingsStore);
  const captureToggleDisabled = $derived(
    captureState.saving || (!captureState.captureSupported && !captureState.enabled),
  );
  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const hasCheckpoints = $derived((listData?.entries.length ?? 0) > 0);
  const showSetupCard = $derived(
    captureState.loaded && !captureState.enabled && !hasCheckpoints && !query.trim(),
  );
  const showListCaptureBar = $derived(
    captureState.loaded && (captureState.enabled || hasCheckpoints),
  );

  onMount(() => {
    void loadTurnCheckpointSettings();
  });

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function resetRestoreState() {
    restoreGuard?.cancel();
    restoring = false;
    confirmDirtyRestore = false;
    restoreError = null;
    restoreSuccess = null;
  }

  async function toggleCapture(next: boolean) {
    if (next === captureState.enabled || captureToggleDisabled) return;
    captureError = null;
    try {
      await setTurnCheckpointCaptureEnabled(next);
    } catch (err) {
      captureError = describeError(err, "settings");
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
          resetRestoreState();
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
    resetRestoreState();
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
    resetRestoreState();
    selected = null;
    diffData = null;
    diffError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  async function runRestore(force: boolean) {
    const targetRepo = repoPath;
    const targetTurn = selected;
    if (!targetRepo || !targetTurn || restoring) return;

    restoreGuard?.cancel();
    const guard = createAsyncGuard();
    restoreGuard = guard;
    restoring = true;
    restoreError = null;
    restoreSuccess = null;
    if (!force) confirmDirtyRestore = false;

    try {
      const result = await restoreTurnCheckpoint(targetRepo, targetTurn.ref_name, { force });
      if (!guard.isLive() || repoPath !== targetRepo) return;
      confirmDirtyRestore = false;
      restoreSuccess = result;
      await Promise.all([refresh(), Promise.resolve(onRestored?.(result))]);
    } catch (err) {
      if (!guard.isLive() || repoPath !== targetRepo) return;
      if (!force && isDirtyWorktreeRestoreError(err)) {
        confirmDirtyRestore = true;
        restoreError = null;
      } else {
        confirmDirtyRestore = false;
        restoreError = describeError(err, "diff");
      }
    } finally {
      if (guard.isLive()) restoring = false;
    }
  }

  $effect(() => {
    const nextRepo = repoPath;
    if (nextRepo === lastRepoPath) return;
    lastRepoPath = nextRepo;
    backToList();
    listData = null;
    void refresh();
  });

  onDestroy(() => {
    listGuard?.cancel();
    diffGuard?.cancel();
    restoreGuard?.cancel();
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
      {#if captureState.loaded}
        <div class="flex items-center gap-1.5 shrink-0">
          <span class="text-micro text-textMuted">
            {captureState.enabled ? "Capture on" : "Capture off"}
          </span>
          <Toggle
            ariaLabel="Turn checkpoint capture"
            checked={captureState.enabled}
            disabled={captureToggleDisabled}
            onchange={(next) => void toggleCapture(next)}
          />
        </div>
      {/if}
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2.5">
      <div class="inline-block max-w-full truncate rounded border border-border bg-surface/70 px-2 py-0.5 font-mono text-micro text-textMuted">
        {#if diffData}
          {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
        {:else}
          {shortHash(selected.commit)}
        {/if}
      </div>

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
        <div class="gp-segmented p-0.5! inline-flex w-full" role="group" aria-label="Diff base">
          <button
            type="button"
            class="gp-seg-btn flex-1 justify-center px-1.5! text-micro"
            aria-pressed={againstPrevious}
            data-active={againstPrevious ? "true" : "false"}
            onclick={() => setCompareMode(true)}
          >
            Previous turn
          </button>
          <button
            type="button"
            class="gp-seg-btn flex-1 justify-center px-1.5! text-micro"
            aria-pressed={!againstPrevious}
            data-active={!againstPrevious ? "true" : "false"}
            onclick={() => setCompareMode(false)}
          >
            Since HEAD
          </button>
        </div>
      {/if}

      <button
        type="button"
        class="gp-btn-primary w-full justify-center text-micro!"
        data-testid="turn-checkpoint-restore-btn"
        disabled={restoring}
        onclick={() => void runRestore(false)}
      >
        {restoring ? "Restoring…" : "Restore checkpoint"}
      </button>

      {#if confirmDirtyRestore}
        <div
          class="rounded-lg border border-warn/65 bg-warn/10 p-2.5 space-y-2 text-micro"
          data-testid="turn-checkpoint-dirty-confirm"
          role="alert"
        >
          <div class="space-y-1">
            <div class="font-semibold text-text">Uncommitted edits in worktree</div>
            <p class="text-textMuted leading-relaxed">
              Restoring overwrites local changes. Waylode saves an undo snapshot first.
            </p>
          </div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn-primary flex-1 justify-center text-micro!"
              data-size="sm"
              data-testid="turn-checkpoint-overwrite-btn"
              disabled={restoring}
              onclick={() => void runRestore(true)}
            >
              {restoring ? "Restoring…" : "Overwrite and restore"}
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={restoring}
              onclick={() => (confirmDirtyRestore = false)}
            >
              Cancel
            </button>
          </div>
        </div>
      {/if}

      {#if restoreSuccess}
        <div
          class="gp-notice text-micro flex items-start gap-1.5"
          data-tone="ok"
          data-testid="turn-checkpoint-restore-success"
          role="status"
        >
          <CheckCircle2 size={13} class="text-ok shrink-0 mt-0.5" />
          <span>
            Restored checkpoint. Undo snapshot <code class="font-mono">#{restoreSuccess.op_snapshot_seq}</code> saved.
          </span>
        </div>
      {/if}

      {#if restoreError}
        <div class="gp-notice text-micro" data-tone="danger" role="alert">
          {restoreError}
        </div>
      {/if}

      {#if captureError}
        <div class="gp-notice text-micro" data-tone="danger" role="alert">
          {captureError}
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
    {#if showListCaptureBar}
      <div class="shrink-0 flex items-center justify-between gap-2 px-2 py-1.5 bg-surface/40">
        <span class="text-micro font-medium text-textMuted">
          {captureState.enabled ? "Capture on" : "Capture off"}
        </span>
        <Toggle
          ariaLabel="Turn checkpoint capture"
          checked={captureState.enabled}
          disabled={captureToggleDisabled}
          onchange={(next) => void toggleCapture(next)}
        />
      </div>
      {#if !captureState.captureSupported}
        <div class="shrink-0 px-2 pb-1.5 text-micro text-textMuted bg-surface/40">
          Automatic hook capture requires macOS; existing checkpoints can still be inspected and restored.
        </div>
      {/if}
    {/if}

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
      {#if captureError}
        <div class="gp-notice m-1 text-micro" data-tone="danger" role="alert">
          {captureError}
        </div>
      {/if}

      {#if loading && !listData}
        <div class="p-2 text-micro text-textMuted">Loading turn checkpoints…</div>
      {:else if loadError}
        <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
          <div>{loadError}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
        </div>
      {:else if showSetupCard}
        <div
          class="m-1 rounded-lg border border-border bg-surface/60 p-3 space-y-2 text-micro"
          data-testid="turn-checkpoints-setup-card"
        >
          <div class="flex items-center gap-1.5 font-medium text-text">
            <History size={14} class="text-accent shrink-0" />
            <span>Turn checkpoints are off</span>
          </div>
          <p class="text-textMuted leading-relaxed">
            Capture is off by default for Claude Code and Antigravity hooks so Waylode never hashes
            worktrees without your consent.
          </p>
          {#if captureState.captureSupported}
            <button
              type="button"
              class="gp-btn-primary w-full justify-center text-micro!"
              data-testid="turn-checkpoints-enable-btn"
              disabled={captureState.saving}
              onclick={() => void toggleCapture(true)}
            >
              {captureState.saving ? "Enabling…" : "Enable turn checkpoints"}
            </button>
          {:else}
            <p class="text-textMuted leading-relaxed">
              Automatic hook capture requires macOS. Any checkpoints already recorded in this
              repository can still be inspected and restored here.
            </p>
          {/if}
        </div>
      {:else if filtered.length === 0}
        <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
          <History size={16} />
          <span>{hasCheckpoints ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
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
