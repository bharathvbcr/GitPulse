<script lang="ts">
  /**
   * Per-turn checkpoint timeline embedded in Mavi Changes (`Checkpoints` tab).
   *
   * Lets developers inspect per-turn diffs (`diffTurnCheckpoint`), rewind the
   * current worktree in place (`restoreTurnCheckpoint`, recording the pre-restore
   * `op_snapshot_ref`), or fork a sibling worktree from any captured turn
   * (`onConfirmFork`).
   */
  import {
    ArrowLeft,
    GitBranch,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
  } from "@lucide/svelte";
  import { untrack } from "svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeError } from "../../ui/copy/describeFailure";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../../diff/turnCheckpoints";
  import {
    buildTurnRewindPlan,
    filterCheckpointsForSession,
    isDirtyWorktreeRestoreError,
    shortCheckpointStamp,
    turnDisplayLabel,
    type TurnRewindActionMode,
    type TurnRewindPlan,
  } from "../../ops/turnRewind";

  interface Props {
    repoPath: string | null;
    threadKey?: string | null;
    sessionId?: string | null;
    remote?: boolean;
    focusedCheckpointId?: string | null;
    refreshTrigger?: number;
    undoTrigger?: number;
    initialEntries?: readonly TurnCheckpointSummary[];
    onInspectDiff?: (checkpoint: TurnCheckpointSummary, diff: TurnCheckpointDiff) => void;
    onConfirmRewind?: (
      checkpoint: TurnCheckpointSummary,
      result: TurnCheckpointRestore,
      sourceThreadKey?: string | null,
    ) => void;
    onConfirmFork?: (checkpoint: TurnCheckpointSummary) => Promise<void> | void;
  }

  let {
    repoPath,
    threadKey = null,
    sessionId = null,
    remote = false,
    focusedCheckpointId = null,
    refreshTrigger = 0,
    undoTrigger = 0,
    initialEntries,
    onInspectDiff,
    onConfirmRewind,
    onConfirmFork,
  }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(
    untrack(() =>
      initialEntries
        ? {
            key: "initial",
            entries: [...initialEntries],
            total: initialEntries.length,
            truncated: false,
          }
        : null,
    ),
  );
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let showAll = $state(false);

  let pendingPlan = $state<TurnRewindPlan | null>(null);
  let actionBusy = $state(false);
  let actionError = $state<string | null>(null);
  let forceRewindAvailable = $state(false);
  let lastRestoreNotice = $state<string | null>(null);

  let inspected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(true);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let handledUndoTrigger = 0;

  let allEntries = $derived(listData?.entries ?? []);
  let sessionMatches = $derived(
    sessionId ? allEntries.filter((entry) => entry.session_id === sessionId) : allEntries,
  );
  let visibleEntries = $derived(filterCheckpointsForSession(allEntries, sessionId, showAll));

  function previousIdFor(turnId: string): string | null {
    const entries = visibleEntries;
    const idx = entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= entries.length) return null;
    return entries[idx + 1]!.id;
  }

  let previousTurnId = $derived(inspected ? previousIdFor(inspected.id) : null);

  export async function refresh() {
    if (remote || !repoPath) {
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
        if (inspected && !next.entries.some((entry) => entry.id === inspected?.id)) {
          inspected = null;
          diffData = null;
        }
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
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
        onInspectDiff?.(entry, next);
      }
    } catch (err) {
      if (guard.isLive()) diffError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  export function openDiff(entry: TurnCheckpointSummary) {
    inspected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    void loadDiffFor(entry, hasPrev);
  }

  function closeDiff() {
    diffGuard?.cancel();
    inspected = null;
    diffData = null;
    diffError = null;
  }

  export function armAction(mode: TurnRewindActionMode, entry: TurnCheckpointSummary) {
    pendingPlan = buildTurnRewindPlan(mode, entry);
    actionError = null;
    forceRewindAvailable = false;
  }

  function cancelPlan() {
    if (actionBusy) return;
    pendingPlan = null;
    actionError = null;
    forceRewindAvailable = false;
  }

  export async function confirmPlan(force = false) {
    if (!pendingPlan || !repoPath || actionBusy) return;
    const plan = pendingPlan;
    const targetRepoPath = repoPath;
    const sourceThreadKey = threadKey;
    actionBusy = true;
    actionError = null;
    try {
      if (plan.mode === "rewind") {
        const result = await restoreTurnCheckpoint(targetRepoPath, plan.checkpoint.ref_name, {
          worktreePath: targetRepoPath,
          force,
        });
        pendingPlan = null;
        forceRewindAvailable = false;
        lastRestoreNotice = `Rewound to ${turnDisplayLabel(plan.checkpoint)}. Pre-restore snapshot: ${result.op_snapshot_ref}`;
        onConfirmRewind?.(plan.checkpoint, result, sourceThreadKey);
        void refresh();
      } else {
        await onConfirmFork?.(plan.checkpoint);
        pendingPlan = null;
        forceRewindAvailable = false;
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      actionError = message;
      if (plan.mode === "rewind" && !force && isDirtyWorktreeRestoreError(message)) {
        forceRewindAvailable = true;
      }
    } finally {
      actionBusy = false;
    }
  }

  $effect(() => {
    void repoPath;
    void remote;
    void refreshTrigger;
    if (initialEntries && refreshTrigger === 0) return;
    void refresh();
    return () => {
      listGuard?.cancel();
    };
  });

  $effect(() => {
    void repoPath;
    void remote;
    return () => {
      diffGuard?.cancel();
      diffLoading = false;
    };
  });

  $effect(() => {
    if (undoTrigger > 0 && undoTrigger !== handledUndoTrigger) {
      const latest = visibleEntries[0] ?? allEntries[0];
      if (latest) {
        handledUndoTrigger = undoTrigger;
        closeDiff();
        armAction("rewind", latest);
      }
    }
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta" data-testid="turn-rewind-timeline">
  {#if remote}
    <div class="p-3">
      <div class="gp-notice text-meta" data-tone="info" data-testid="turn-checkpoints-remote-notice" role="status">
        Turn checkpoints and worktree forks apply to local repositories only. SSH remote threads do not capture local git turn refs.
      </div>
    </div>
  {:else if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a local repository thread to browse turn checkpoints.</div>
  {:else if inspected}
    <div class="shrink-0 flex items-center justify-between gap-1.5 px-3 py-2">
      <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={closeDiff}>
        <ArrowLeft size={11} aria-hidden="true" />
        <span>Checkpoints</span>
      </button>
      <span class="font-mono text-micro text-textMuted truncate">
        {#if diffData}
          {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
        {:else}
          {shortCheckpointStamp(inspected.commit || inspected.id)}
        {/if}
      </span>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-3 space-y-2.5">
      <div class="space-y-1">
        <div class="flex items-center justify-between gap-2">
          <span class="font-medium text-xs text-textPrimary truncate">{turnDisplayLabel(inspected)}</span>
          <span class="font-mono text-micro text-textMuted shrink-0">cp: {shortCheckpointStamp(inspected.commit || inspected.id)}</span>
        </div>
        <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-micro font-mono text-textMuted">
          <span>{formatRelativeTurnTime(inspected.created_at)}</span>
          {#if inspected.branch}<span>{inspected.branch}</span>{/if}
          <span>
            {#if !inspected.stats_complete}~{/if}<span class="text-ok">+{inspected.additions}</span>
            <span class="text-danger">−{inspected.deletions}</span>
          </span>
        </div>
      </div>

      {#if previousTurnId && inspected.parent !== null}
        <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Diff base">
          <button
            type="button"
            class="gp-seg-btn px-1.5! text-micro"
            aria-pressed={againstPrevious}
            data-active={againstPrevious}
            onclick={() => {
              againstPrevious = true;
              if (inspected) void loadDiffFor(inspected, true);
            }}
          >
            Previous turn
          </button>
          <button
            type="button"
            class="gp-seg-btn px-1.5! text-micro"
            aria-pressed={!againstPrevious}
            data-active={!againstPrevious}
            onclick={() => {
              againstPrevious = false;
              if (inspected) void loadDiffFor(inspected, false);
            }}
          >
            Since HEAD
          </button>
        </div>
      {/if}

      {#if totalOmittedFiles(inspected.omissions) > 0 || inspected.omissions.wholesale}
        <div class="gp-notice text-micro space-y-0.5" data-tone="warn">
          <div class="flex items-center gap-1 font-medium text-textPrimary">
            <ShieldAlert size={12} class="text-warn shrink-0" aria-hidden="true" />
            <span>Partial checkpoint</span>
          </div>
          {#each formatOmissionSummary(inspected.omissions) as note (note)}
            <div class="text-textMuted">{note}</div>
          {/each}
        </div>
      {/if}

      {#if !previousTurnId && inspected.parent === null}
        <div class="rounded border border-border px-2.5 py-2 text-micro text-textMuted">
          Initial checkpoint has no parent commit or earlier turn to diff against.
        </div>
      {:else if diffLoading}
        <div class="py-3 text-micro text-textMuted">Loading checkpoint diff…</div>
      {:else if diffError}
        <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
          <div>{diffError}</div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => inspected && void loadDiffFor(inspected, againstPrevious)}
          >
            Try again
          </button>
        </div>
      {:else if diffData}
        <UnifiedPatchView
          patch={diffData.patch}
          truncated={diffData.truncated}
          redacted={diffData.redacted}
          defaultExpandLimit={4}
          emptyMessage="No textual diff recorded for this checkpoint."
        />
      {/if}
    </div>
  {:else}
    <div class="shrink-0 flex items-center justify-between gap-2 px-3 py-2">
      {#if sessionId}
        <div class="gp-segmented" data-size="sm" role="group" aria-label="Checkpoint scope">
          <button
            type="button"
            class="gp-seg-btn"
            data-active={!showAll}
            aria-pressed={!showAll}
            onclick={() => (showAll = false)}
          >
            This thread
          </button>
          <button
            type="button"
            class="gp-seg-btn"
            data-active={showAll}
            aria-pressed={showAll}
            onclick={() => (showAll = true)}
          >
            All ({allEntries.length})
          </button>
        </div>
      {:else}
        <span class="text-micro text-textMuted">Worktree checkpoints ({allEntries.length})</span>
      {/if}
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        aria-label="Refresh checkpoints"
        title="Refresh checkpoints"
        disabled={loading}
        onclick={() => void refresh()}
      >
        <RefreshCw size={12} class={loading ? "animate-spin" : ""} aria-hidden="true" />
      </button>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-3 space-y-2.5">
      {#if lastRestoreNotice}
        <div class="gp-notice text-micro flex items-start justify-between gap-2" data-tone="info" role="status">
          <span class="break-all">{lastRestoreNotice}</span>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="ghost"
            data-size="sm"
            onclick={() => (lastRestoreNotice = null)}
          >
            Dismiss
          </button>
        </div>
      {/if}

      {#if pendingPlan}
        <div
          class="gp-notice space-y-2"
          data-tone="warn"
          data-testid="turn-rewind-confirm-card"
          role="region"
          aria-label={pendingPlan.title}
        >
          <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
            {#if pendingPlan.mode === "fork"}
              <GitBranch size={13} class="text-warn shrink-0" aria-hidden="true" />
            {:else}
              <RotateCcw size={13} class="text-warn shrink-0" aria-hidden="true" />
            {/if}
            <span>{pendingPlan.title}</span>
          </div>
          <div class="rounded border border-border bg-background/60 px-2 py-1">
            <code class="font-mono text-micro text-textPrimary break-all">{pendingPlan.refDisplay}</code>
          </div>
          <p class="text-micro text-textMuted">{pendingPlan.description}</p>
          {#if pendingPlan.isPartial && pendingPlan.omissions.length > 0}
            <div class="rounded border border-warn bg-warn/10 px-2 py-1.5 text-micro space-y-0.5" data-testid="turn-rewind-omissions">
              <div class="flex items-center gap-1 font-medium text-textPrimary">
                <ShieldAlert size={11} class="text-warn shrink-0" aria-hidden="true" />
                <span>Partial checkpoint omissions</span>
              </div>
              {#each pendingPlan.omissions as note (note)}
                <div class="text-textMuted">{note}</div>
              {/each}
            </div>
          {/if}
          {#if actionError}
            <p class="text-micro text-danger" role="alert">{actionError}</p>
          {/if}
          <div class="flex items-center justify-end gap-1.5 pt-0.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="secondary"
              data-size="sm"
              disabled={actionBusy}
              onclick={cancelPlan}
            >
              Cancel
            </button>
            {#if forceRewindAvailable && pendingPlan.mode === "rewind"}
              <button
                type="button"
                class="gp-btn"
                data-variant="danger"
                data-size="sm"
                disabled={actionBusy}
                data-testid="turn-rewind-force-btn"
                onclick={() => void confirmPlan(true)}
              >
                {actionBusy ? "Rewinding…" : "Force rewind"}
              </button>
            {:else}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={actionBusy}
                data-testid="turn-rewind-confirm-btn"
                onclick={() => void confirmPlan(false)}
              >
                {actionBusy
                  ? pendingPlan.mode === "fork"
                    ? "Forking…"
                    : "Rewinding…"
                  : pendingPlan.confirmLabel}
              </button>
            {/if}
          </div>
        </div>
      {/if}

      {#if loadError}
        <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
          <div>{loadError}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>
            Try again
          </button>
        </div>
      {:else if loading && !listData}
        <div class="py-6 text-center text-micro text-textMuted">Loading turn checkpoints…</div>
      {:else if visibleEntries.length === 0}
        <div class="py-6 text-center space-y-2 text-micro text-textMuted">
          <History size={18} class="mx-auto opacity-60" aria-hidden="true" />
          {#if sessionId && !showAll && allEntries.length > 0}
            <p>No checkpoints recorded for this session yet.</p>
            <button
              type="button"
              class="gp-btn"
              data-variant="secondary"
              data-size="sm"
              onclick={() => (showAll = true)}
            >
              Show all {allEntries.length} worktree checkpoints
            </button>
          {:else}
            <p>No turn checkpoints captured in this repository yet.</p>
            <p>Completed turns in trusted local repositories capture checkpoints automatically.</p>
          {/if}
        </div>
      {:else}
        <div class="flex flex-col gap-2">
          {#each visibleEntries as entry, index (entry.id)}
            {@const isFocused = focusedCheckpointId === entry.id || focusedCheckpointId === entry.commit}
            {@const isPartial = totalOmittedFiles(entry.omissions) > 0 || Boolean(entry.omissions.wholesale)}
            <article
              class="gp-card p-2.5 flex flex-col gap-2 transition-colors"
              class:border-accent={isFocused}
              data-testid="turn-checkpoint-card"
              data-checkpoint-id={entry.id}
            >
              <div class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs font-medium text-textPrimary truncate">{turnDisplayLabel(entry)}</span>
                  {#if index === 0}
                    <span class="gp-chip shrink-0" data-tone="ok">Latest</span>
                  {/if}
                  {#if isPartial}
                    <span class="gp-chip shrink-0" data-tone="warn" title={formatOmissionSummary(entry.omissions).join(" · ")}>
                      Partial
                    </span>
                  {/if}
                </div>
                <span class="font-mono text-micro text-textMuted shrink-0">
                  cp: {shortCheckpointStamp(entry.commit || entry.id)}
                </span>
              </div>

              <div class="flex items-center justify-between text-micro font-mono">
                <span class="text-textMuted">
                  {entry.files} {entry.files === 1 ? "file" : "files"}
                  {#if entry.created_at > 0}· {formatRelativeTurnTime(entry.created_at)}{/if}
                </span>
                <span class="tabular-nums" title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}>
                  {#if !entry.stats_complete}~{/if}<span class="text-ok">+{entry.additions}</span>
                  <span class="text-danger">−{entry.deletions}</span>
                </span>
              </div>

              <div class="flex items-center gap-1.5 pt-1">
                <button
                  type="button"
                  class="gp-btn flex-1 justify-center"
                  data-variant="secondary"
                  data-size="sm"
                  data-testid="turn-checkpoint-diff-btn"
                  onclick={() => openDiff(entry)}
                >
                  Diff
                </button>
                <button
                  type="button"
                  class="gp-btn flex-1 justify-center"
                  data-variant="secondary"
                  data-size="sm"
                  data-testid="turn-checkpoint-rewind-btn"
                  onclick={() => armAction("rewind", entry)}
                >
                  Rewind
                </button>
                <button
                  type="button"
                  class="gp-btn flex-1 justify-center"
                  data-variant="secondary"
                  data-size="sm"
                  data-testid="turn-checkpoint-fork-btn"
                  onclick={() => armAction("fork", entry)}
                >
                  Fork
                </button>
              </div>
            </article>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</div>
