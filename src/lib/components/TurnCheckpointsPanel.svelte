<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import ArrowLeft from "@lucide/svelte/icons/arrow-left";
  import Filter from "@lucide/svelte/icons/filter";
  import History from "@lucide/svelte/icons/history";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Settings from "@lucide/svelte/icons/settings";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { TURN_CHECKPOINT_AVAILABILITY, TURN_CHECKPOINT_DIRECT_NOTE } from "../ui/platformCopy";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    isDirtyWorkingTreeRestoreError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSettingsView,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    onRestored?: (result: TurnCheckpointRestore) => void;
    /** Optional initial settings override for deterministic tests / SSR previews. */
    initialSettings?: TurnCheckpointSettingsView | null;
  }

  let { repoPath, onRestored, initialSettings = null }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let loadedSettings = $state<TurnCheckpointSettingsView | null>(null);
  const checkpointSettings = $derived(loadedSettings ?? initialSettings);
  let enablingCapture = $state(false);
  let enableError = $state<string | null>(null);

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  type RestorePhase = "idle" | "confirm" | "dirty-confirm" | "restoring";
  let restorePhase = $state<RestorePhase>("idle");
  let restoreError = $state<string | null>(null);
  let restoreResult = $state<TurnCheckpointRestore | null>(null);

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

  function resetRestoreState() {
    restorePhase = "idle";
    restoreError = null;
    restoreResult = null;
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
      const [next, settings] = await Promise.all([
        listTurnCheckpoints(repoPath, 60),
        getTurnCheckpointSettings().catch(() => checkpointSettings),
      ]);
      if (guard.isLive()) {
        listData = next;
        if (settings) loadedSettings = settings;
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

  async function enableTurnCheckpoints() {
    if (enablingCapture || checkpointSettings?.supported === false) return;
    enablingCapture = true;
    enableError = null;
    try {
      loadedSettings = await saveTurnCheckpointSettings(true);
    } catch (err) {
      enableError = describeError(err, "repo");
    } finally {
      enablingCapture = false;
    }
  }

  function openTurnCheckpointSettings() {
    if (typeof window === "undefined") return;
    window.dispatchEvent(
      new CustomEvent("waylode:open-settings", {
        detail: { section: "agents", setting: "turn-checkpoints" },
      }),
    );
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
    if (!selected || restorePhase === "restoring") return;
    restoreError = null;
    restoreResult = null;
    restorePhase = "confirm";
  }

  async function runRestore(force: boolean) {
    if (!repoPath || !selected || restorePhase === "restoring") return;
    restorePhase = "restoring";
    restoreError = null;
    restoreResult = null;
    try {
      const result = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force });
      restoreResult = result;
      restorePhase = "idle";
      onRestored?.(result);
      void refresh();
    } catch (err) {
      if (!force && isDirtyWorkingTreeRestoreError(err)) {
        restoreError =
          "Working tree has uncommitted changes. Confirm overwrite to replace them (a pre-restore undo snapshot will still be recorded).";
        restorePhase = "dirty-confirm";
      } else {
        restoreError = describeError(err, "repo");
        restorePhase = "idle";
      }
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
        if (restorePhase === "confirm" || restorePhase === "dirty-confirm") {
          resetRestoreState();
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
        {#if diffData}
          {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
        {:else}
          {shortHash(selected.commit)}
        {/if}
      </span>
      <button
        type="button"
        class="gp-btn text-micro!"
        data-size="sm"
        data-testid="turn-checkpoint-restore-btn"
        disabled={restorePhase === "restoring"}
        onclick={requestRestore}
      >
        <RotateCcw size={11} />
        <span>{restorePhase === "restoring" ? "Restoring…" : "Restore"}</span>
      </button>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
      {#if restorePhase === "confirm"}
        <div
          class="rounded border border-border bg-surface/80 px-2.5 py-2 text-micro space-y-1.5"
          role="region"
          aria-label="Confirm checkpoint restore"
          data-testid="turn-checkpoint-restore-confirm"
        >
          <div class="font-medium text-textPrimary">Restore this turn checkpoint?</div>
          <div class="text-textMuted">
            Replaces tracked files in the working tree with snapshot <code>{shortHash(selected.commit)}</code>.
            A pre-restore snapshot is recorded under <code>refs/gitpulse/ops/</code> before any files change.
          </div>
          <div class="flex items-center gap-1.5 pt-0.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-variant="primary"
              data-testid="turn-checkpoint-restore-confirm-btn"
              onclick={() => void runRestore(false)}
            >
              Confirm restore
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              onclick={resetRestoreState}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else if restorePhase === "dirty-confirm"}
        <div
          class="gp-notice space-y-1.5 text-micro"
          data-tone="warn"
          role="alert"
          data-testid="turn-checkpoint-dirty-confirm"
        >
          <div class="font-medium">Uncommitted changes detected</div>
          <div>{restoreError}</div>
          <div class="flex flex-wrap items-center gap-1.5 pt-0.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-tone="danger"
              data-testid="turn-checkpoint-overwrite-btn"
              onclick={() => void runRestore(true)}
            >
              Overwrite uncommitted changes
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              onclick={resetRestoreState}
            >
              Cancel
            </button>
          </div>
        </div>
      {:else if restoreError}
        <div class="gp-notice space-y-1 text-micro" data-tone="danger" role="alert" data-testid="turn-checkpoint-restore-error">
          <div>{restoreError}</div>
        </div>
      {/if}

      {#if restoreResult}
        <div
          class="rounded border border-ok/35 bg-ok/10 px-2.5 py-2 text-micro space-y-1"
          role="status"
          data-testid="turn-checkpoint-restore-success"
        >
          <div class="font-medium text-textPrimary">
            Restored snapshot {shortHash(restoreResult.commit)}
          </div>
          <div class="text-textMuted break-all">
            Undo reference: <code data-testid="turn-checkpoint-op-ref">{restoreResult.op_snapshot_ref}</code>
          </div>
        </div>
      {/if}

      <div class="space-y-1">
        <div class="font-medium text-textPrimary break-words">{selected.label || selected.id}</div>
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
          <div class="flex items-center gap-1 font-medium text-textPrimary">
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
        class="flex-1 min-w-0 bg-transparent text-micro text-textPrimary outline-none placeholder:text-textMuted"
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
        {#if listData?.entries.length}
          <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
            <History size={16} />
            <span>No turns match filter.</span>
          </div>
        {:else if checkpointSettings && !checkpointSettings.enabled}
          <div
            class="flex flex-col items-center justify-center gap-2 p-4 text-center text-micro text-textMuted"
            data-testid="turn-checkpoints-disabled-empty"
          >
            <History size={16} />
            <span class="font-medium text-textPrimary">Turn checkpoint capture is off by default.</span>
            <span>
              {#if checkpointSettings.supported}
                Enable capture to snapshot the working tree under <code>refs/gitpulse/turns/</code> at agent turn boundaries.
                {#if checkpointSettings.direct}{TURN_CHECKPOINT_DIRECT_NOTE}{/if}
              {:else}
                {TURN_CHECKPOINT_AVAILABILITY} Existing checkpoints still appear here when present.
              {/if}
            </span>
            <div class="flex flex-wrap items-center justify-center gap-1.5 pt-1">
              <button
                type="button"
                class="gp-btn text-micro!"
                data-size="sm"
                data-variant="primary"
                data-testid="turn-checkpoints-enable-btn"
                disabled={enablingCapture || !checkpointSettings.supported}
                onclick={() => void enableTurnCheckpoints()}
              >
                {enablingCapture ? "Enabling…" : "Enable turn checkpoints"}
              </button>
              <button
                type="button"
                class="gp-btn text-micro!"
                data-size="sm"
                data-testid="turn-checkpoints-open-settings-btn"
                onclick={openTurnCheckpointSettings}
              >
                <Settings size={11} />
                <span>Open Settings</span>
              </button>
            </div>
            {#if enableError}
              <p class="text-danger text-micro" role="alert">{enableError}</p>
            {/if}
          </div>
        {:else}
          <div
            class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted"
            data-testid="turn-checkpoints-enabled-empty"
          >
            <History size={16} />
            <span>No turn checkpoints recorded yet.</span>
            <span class="opacity-75">
              Waiting for the next agent turn snapshot under <code>refs/gitpulse/turns/</code>.
            </span>
          </div>
        {/if}
      {:else}
        {#each filtered as entry (entry.id)}
          {@const omitted = totalOmittedFiles(entry.omissions)}
          <button
            type="button"
            class="w-full rounded border border-border/65 bg-background/60 px-2 py-1.5 text-left hover:border-accent/65 transition-colors space-y-1"
            onclick={() => selectTurn(entry)}
          >
            <div class="flex items-start justify-between gap-1.5">
              <span class="text-micro font-medium text-textPrimary line-clamp-2">{entry.label || entry.id}</span>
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
