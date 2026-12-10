<script lang="ts">
  import {
    ArrowLeft,
    Filter,
    History,
    Info,
    RefreshCw,
    RotateCcw,
    Settings,
    ShieldAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { hostPlatform } from "../stores/platformStore";
  import { askConfirm } from "../stores/modalStore";
  import {
    loadTurnCheckpointSettings,
    saveTurnCheckpointEnabled,
    turnCheckpointStore,
  } from "../stores/turnCheckpointStore";
  import Toggle from "./Toggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    classifyTurnCheckpointsEmptyState,
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    runRestoreTurnCheckpointFlow,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
  }

  let { repoPath }: Props = $props();

  const isMac = $derived($hostPlatform.os === "macos");
  const captureEnabled = $derived($turnCheckpointStore.enabled);

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let settingsBusy = $state(false);
  let settingsError = $state<string | null>(null);

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let restoring = $state(false);
  let restoreNotice = $state<TurnCheckpointRestore | null>(null);
  let restoreError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const emptyKind = $derived(
    classifyTurnCheckpointsEmptyState({
      isMac,
      captureEnabled,
      totalEntries: listData?.entries.length ?? 0,
    }),
  );

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function openAgentSettings() {
    window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "agents" } }));
  }

  async function setCaptureEnabled(next: boolean) {
    if (!isMac || settingsBusy) return;
    settingsBusy = true;
    settingsError = null;
    try {
      await saveTurnCheckpointEnabled(next);
    } catch (err) {
      settingsError = describeError(err, "settings");
    } finally {
      settingsBusy = false;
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

  async function handleRestore() {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    restoreError = null;
    restoreNotice = null;
    try {
      const outcome = await runRestoreTurnCheckpointFlow({
        repoPath,
        checkpoint: selected,
        confirm: askConfirm,
      });
      if (outcome.status === "restored") {
        restoreNotice = outcome.result;
        await refresh();
      }
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      restoring = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    restoreNotice = null;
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
    restoreNotice = null;
    restoreError = null;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  $effect(() => {
    void loadTurnCheckpointSettings().catch((err) => {
      settingsError = describeError(err, "settings");
    });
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
    <div
      class="shrink-0 mx-2 mt-1.5 mb-1 flex items-center justify-between gap-2 rounded-lg border border-border/65 bg-surface px-2 py-1.5"
      data-testid="turn-checkpoints-status-bar"
    >
      <div class="min-w-0 flex flex-col">
        <span class="text-micro font-medium text-textPrimary leading-tight">Turn checkpoints</span>
        <span
          class="text-micro font-mono leading-tight {isMac && captureEnabled ? 'text-accent' : 'text-textMuted'}"
          data-testid="turn-checkpoints-status-label"
        >
          {#if !isMac}
            macOS only
          {:else if captureEnabled}
            On (macOS)
          {:else}
            Off (macOS)
          {/if}
        </span>
      </div>
      <div class="shrink-0 flex items-center gap-1.5">
        <Toggle
          ariaLabel="Toggle turn checkpoints"
          checked={isMac && captureEnabled}
          disabled={!isMac || settingsBusy}
          onchange={(next) => void setCaptureEnabled(next)}
        />
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Open turn checkpoint settings"
          title="Open Settings → Agents"
          onclick={openAgentSettings}
        >
          <Settings size={12} />
        </button>
      </div>
    </div>

    {#if settingsError}
      <div class="gp-notice mx-2 mb-1" data-tone="danger" role="alert" data-testid="turn-checkpoints-settings-error">
        <div class="min-w-0 flex-1">{settingsError}</div>
      </div>
    {/if}

    {#if selected}
      <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5">
        <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
          <ArrowLeft size={11} />
          <span>Turns</span>
        </button>
        <span class="font-mono text-micro text-textMuted truncate rounded border border-border/65 bg-surface px-1.5 py-0.5">
          {#if diffData}
            {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
          {:else}
            {shortHash(selected.commit)}
          {/if}
        </span>
      </div>

      <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2.5">
        <div class="space-y-1">
          <button
            type="button"
            class="gp-btn w-full justify-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={restoring}
            onclick={() => void handleRestore()}
            data-testid="turn-checkpoint-restore-btn"
          >
            <RotateCcw size={12} class={restoring ? "animate-spin" : ""} />
            <span>{restoring ? "Restoring…" : "Restore checkpoint"}</span>
          </button>
          <p class="text-micro text-textMuted leading-snug">
            Creates a pre-restore undo snapshot before updating files.
          </p>
        </div>

        {#if restoreNotice}
          <div
            class="gp-notice"
            data-tone="ok"
            role="status"
            data-testid="turn-checkpoint-restore-notice"
          >
            <div class="min-w-0 flex-1 space-y-0.5">
              <div class="font-medium text-textPrimary">
                {restoreNotice.forced ? "Checkpoint restored (uncommitted changes overwritten)." : "Checkpoint restored."}
              </div>
              <div class="text-micro text-textMuted break-all">
                Undo snapshot: <code class="font-mono">{restoreNotice.op_snapshot_ref}</code>
              </div>
            </div>
          </div>
        {/if}

        {#if restoreError}
          <div
            class="gp-notice"
            data-tone="danger"
            role="alert"
            data-testid="turn-checkpoint-restore-error"
          >
            <div class="min-w-0 flex-1">{restoreError}</div>
          </div>
        {/if}

        <div class="pt-1 space-y-1">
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
          {#if emptyKind === "filtered"}
            <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
              <History size={16} />
              <span>No turns match filter.</span>
            </div>
          {:else if emptyKind === "unsupported"}
            <div
              class="m-1 rounded-lg border border-border bg-surface p-3 space-y-1.5 text-micro"
              role="status"
              data-testid="turn-checkpoints-macos-notice"
            >
              <div class="flex items-center gap-1.5 font-medium text-textPrimary">
                <Info size={13} class="shrink-0 text-textMuted" />
                <span>Automatic capture is macOS only</span>
              </div>
              <p class="text-textMuted leading-snug">
                Automatic agent turn checkpoints are only captured on macOS. Existing checkpoints recorded on macOS remain readable here if present.
              </p>
            </div>
          {:else if emptyKind === "disabled"}
            <div
              class="m-1 rounded-lg border border-border bg-surface p-3 space-y-2 text-micro"
              data-testid="turn-checkpoints-activation-card"
            >
              <div class="flex items-center gap-1.5 font-medium text-textPrimary">
                <History size={13} class="shrink-0 text-accent" />
                <span>Turn checkpoints are off</span>
              </div>
              <p class="text-textMuted leading-snug">
                Automatic capture is off by default. Enable it to snapshot agent turns so you can inspect diffs and restore earlier checkpoints.
              </p>
              <button
                type="button"
                class="gp-btn w-full justify-center"
                data-variant="primary"
                data-size="sm"
                disabled={settingsBusy}
                onclick={() => void setCaptureEnabled(true)}
                data-testid="turn-checkpoints-enable-btn"
              >
                {settingsBusy ? "Enabling…" : "Enable turn checkpoints"}
              </button>
            </div>
          {:else}
            <div
              class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted"
              data-testid="turn-checkpoints-waiting-state"
            >
              <History size={16} class="text-accent" />
              <span class="font-medium text-textPrimary">Waiting for agent turns</span>
              <span>Turn checkpoints are active. New snapshots will appear here automatically at agent turn boundaries.</span>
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
  {/if}
</div>
