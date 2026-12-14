<script lang="ts">
  import {
    ArrowLeft,
    Camera,
    Filter,
    GitBranch,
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
    captureTurnCheckpoint,
    checkpointKeyOf,
    defaultForkBranchName,
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    forkTurnCheckpoint,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    isDirtyTreeRestoreError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointSettings,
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
  let allBranches = $state(false);

  let settings = $state<TurnCheckpointSettings | null>(null);
  let settingsSaving = $state(false);
  let settingsError = $state<string | null>(null);

  let capturing = $state(false);
  let captureNotice = $state<{ tone: "ok" | "warn" | "danger"; text: string } | null>(null);

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let restoring = $state(false);
  let confirmDirtyRestore = $state(false);
  let actionNotice = $state<{ tone: "ok" | "danger"; text: string } | null>(null);

  let forkOpen = $state(false);
  let forkMode = $state<"branch" | "worktree">("branch");
  let forkBranchName = $state("");
  let forkWorktreePath = $state("");
  let forking = $state(false);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));

  function previousEntryFor(entry: TurnCheckpointSummary): TurnCheckpointSummary | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.ref_name === entry.ref_name);
    if (idx === -1) return null;
    const key = checkpointKeyOf(entry.ref_name);
    for (let i = idx + 1; i < listData.entries.length; i += 1) {
      const candidate = listData.entries[i];
      if (!key || checkpointKeyOf(candidate.ref_name) === key) {
        return candidate;
      }
    }
    return null;
  }

  const previousTurn = $derived(selected ? previousEntryFor(selected) : null);

  async function loadSettings() {
    settingsError = null;
    try {
      settings = await getTurnCheckpointSettings();
    } catch (err) {
      settingsError = describeError(err, "history");
    }
  }

  async function toggleEnabled() {
    if (settingsSaving) return;
    const nextEnabled = !(settings?.enabled ?? false);
    settingsSaving = true;
    settingsError = null;
    try {
      settings = await saveTurnCheckpointSettings({ enabled: nextEnabled });
    } catch (err) {
      settingsError = describeError(err, "history");
    } finally {
      settingsSaving = false;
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
      const next = await listTurnCheckpoints(repoPath, 60, allBranches);
      if (guard.isLive()) {
        listData = next;
        if (selected && !next.entries.some((entry) => entry.ref_name === selected?.ref_name)) {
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

  async function handleCaptureNow() {
    if (!repoPath || capturing) return;
    capturing = true;
    captureNotice = null;
    try {
      const result = await captureTurnCheckpoint(repoPath, "Manual checkpoint");
      if (result.outcome === "captured") {
        captureNotice = { tone: "ok", text: "Manual checkpoint captured." };
        await refresh();
      } else if (result.outcome === "unchanged") {
        captureNotice = { tone: "warn", text: "Worktree matches the latest checkpoint." };
      } else if (result.outcome === "coalesced") {
        captureNotice = { tone: "warn", text: "A checkpoint capture is already running." };
      } else {
        captureNotice = {
          tone: result.outcome === "skipped" ? "warn" : "danger",
          text: result.reason ?? `Capture ${result.outcome}.`,
        };
      }
    } catch (err) {
      captureNotice = { tone: "danger", text: describeError(err, "history") };
    } finally {
      capturing = false;
    }
  }

  async function loadDiffForSelected(comparePrev: boolean) {
    if (!repoPath || !selected) return;
    const prev = previousEntryFor(selected);
    const againstId = comparePrev ? (prev?.id ?? null) : null;
    const againstRef = comparePrev ? (prev?.ref_name ?? null) : null;
    if (againstId === null && selected.parent === null) {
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
      const next = await diffTurnCheckpoint(repoPath, selected.id, againstId, {
        checkpointRef: selected.ref_name,
        againstRef,
      });
      if (guard.isLive()) diffData = next;
    } catch (err) {
      if (guard.isLive()) diffError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    const hasPrev = previousEntryFor(entry) !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    confirmDirtyRestore = false;
    actionNotice = null;
    forkOpen = false;
    forkBranchName = defaultForkBranchName(entry);
    forkWorktreePath = "";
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
    confirmDirtyRestore = false;
    actionNotice = null;
    forkOpen = false;
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function setScope(nextAllBranches: boolean) {
    if (allBranches === nextAllBranches) return;
    allBranches = nextAllBranches;
    void refresh();
  }

  async function handleRestore(force: boolean) {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    actionNotice = null;
    try {
      const restored = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force });
      confirmDirtyRestore = false;
      actionNotice = {
        tone: "ok",
        text: `Restored tracked files to ${shortHash(restored.commit)} (undo snapshot saved at ${restored.op_snapshot_ref}).`,
      };
      await refresh();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (!force && isDirtyTreeRestoreError(msg)) {
        confirmDirtyRestore = true;
      } else {
        confirmDirtyRestore = false;
        actionNotice = { tone: "danger", text: describeError(err, "history") };
      }
    } finally {
      restoring = false;
    }
  }

  function toggleForkForm() {
    if (!selected) return;
    forkOpen = !forkOpen;
    if (forkOpen && !forkBranchName.trim()) {
      forkBranchName = defaultForkBranchName(selected);
    }
    actionNotice = null;
  }

  async function handleForkSubmit() {
    if (!repoPath || !selected || forking) return;
    const branch = forkBranchName.trim();
    if (!branch) {
      actionNotice = { tone: "danger", text: "Enter a branch name to fork this checkpoint." };
      return;
    }
    const wtPath = forkMode === "worktree" ? forkWorktreePath.trim() : null;
    if (forkMode === "worktree" && !wtPath) {
      actionNotice = { tone: "danger", text: "Enter a target directory path for the new worktree." };
      return;
    }
    forking = true;
    actionNotice = null;
    try {
      const forked = await forkTurnCheckpoint(repoPath, selected.ref_name, branch, wtPath);
      forkOpen = false;
      actionNotice = {
        tone: "ok",
        text: forked.worktree_path
          ? `Forked branch ${forked.branch} into worktree ${forked.worktree_path}.`
          : `Created branch ${forked.branch} at ${shortHash(forked.commit)}.`,
      };
    } catch (err) {
      actionNotice = { tone: "danger", text: describeError(err, "history") };
    } finally {
      forking = false;
    }
  }

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
    captureNotice = null;
    void loadSettings();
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
      <span class="font-mono text-micro text-textMuted truncate">
        {#if diffData}
          {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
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

      <div class="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          disabled={restoring}
          onclick={() => void handleRestore(false)}
        >
          <RotateCcw size={11} />
          <span>{restoring ? "Rewinding…" : "Rewind"}</span>
        </button>
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          aria-expanded={forkOpen}
          onclick={toggleForkForm}
        >
          <GitBranch size={11} />
          <span>Fork</span>
        </button>
      </div>

      {#if confirmDirtyRestore}
        <div class="gp-notice space-y-1.5" data-tone="warn" role="alert">
          <div class="text-micro">
            Working tree has uncommitted changes. Overwrite tracked files? A pre-restore undo snapshot will be saved in <code>refs/gitpulse/ops/</code>.
          </div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={restoring}
              onclick={() => void handleRestore(true)}
            >
              Confirm overwrite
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

      {#if forkOpen}
        <div class="rounded border border-border px-2 py-2 space-y-2">
          <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Fork target">
            <button
              type="button"
              class="gp-seg-btn px-1.5! text-micro"
              aria-pressed={forkMode === "branch"}
              data-active={forkMode === "branch" ? "true" : "false"}
              onclick={() => (forkMode = "branch")}
            >
              New branch
            </button>
            <button
              type="button"
              class="gp-seg-btn px-1.5! text-micro"
              aria-pressed={forkMode === "worktree"}
              data-active={forkMode === "worktree" ? "true" : "false"}
              onclick={() => (forkMode = "worktree")}
            >
              New worktree
            </button>
          </div>
          <div class="space-y-1.5">
            <input
              bind:value={forkBranchName}
              type="text"
              placeholder="Branch name (e.g. checkpoint/fix)"
              aria-label="Fork branch name"
              class="w-full rounded border border-border bg-background px-2 py-1 text-micro text-text outline-none"
            />
            {#if forkMode === "worktree"}
              <input
                bind:value={forkWorktreePath}
                type="text"
                placeholder="Worktree path (e.g. /path/to/new-worktree)"
                aria-label="Fork worktree path"
                class="w-full rounded border border-border bg-background px-2 py-1 text-micro text-text outline-none"
              />
            {/if}
          </div>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={forking}
              onclick={() => void handleForkSubmit()}
            >
              {forking ? "Forking…" : forkMode === "worktree" ? "Create worktree" : "Create branch"}
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={forking}
              onclick={() => (forkOpen = false)}
            >
              Cancel
            </button>
          </div>
        </div>
      {/if}

      {#if actionNotice}
        <div class="gp-notice text-micro" data-tone={actionNotice.tone} role="status">
          {actionNotice.text}
        </div>
      {/if}

      {#if previousTurn && selected.parent !== null}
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

      {#if !previousTurn && selected.parent === null}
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
    <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5 bg-panel/40">
      <div class="min-w-0 text-micro text-textMuted truncate">
        {#if settings?.enabled}
          <span class="text-ok font-medium">Auto-capture on</span>
        {:else}
          <span>Auto-capture off</span>
        {/if}
      </div>
      <div class="shrink-0 flex items-center gap-1">
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          disabled={settingsSaving}
          aria-pressed={settings?.enabled ?? false}
          onclick={() => void toggleEnabled()}
        >
          {settings?.enabled ? "Disable" : "Enable"}
        </button>
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          disabled={capturing}
          onclick={() => void handleCaptureNow()}
        >
          <Camera size={11} />
          <span>{capturing ? "Capturing…" : "Capture now"}</span>
        </button>
      </div>
    </div>

    {#if settingsError}
      <div class="gp-notice m-1.5 text-micro" data-tone="danger" role="alert">{settingsError}</div>
    {/if}

    {#if captureNotice}
      <div class="gp-notice m-1.5 text-micro" data-tone={captureNotice.tone} role="status">
        {captureNotice.text}
      </div>
    {/if}

    <div class="shrink-0 flex items-center gap-1.5 px-2 py-1.5">
      <div class="gp-segmented p-0.5! inline-flex shrink-0" role="group" aria-label="Branch scope">
        <button
          type="button"
          class="gp-seg-btn px-1.5! text-micro"
          aria-pressed={!allBranches}
          data-active={!allBranches ? "true" : "false"}
          onclick={() => setScope(false)}
        >
          Active
        </button>
        <button
          type="button"
          class="gp-seg-btn px-1.5! text-micro"
          aria-pressed={allBranches}
          data-active={allBranches ? "true" : "false"}
          onclick={() => setScope(true)}
        >
          All branches
        </button>
      </div>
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
          <span class="opacity-75">
            {#if !settings?.enabled}
              Enable auto-capture for agent turn hooks or click Capture now to snapshot manually.
            {:else}
              Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.
            {/if}
          </span>
        </div>
      {:else}
        {#each filtered as entry (entry.ref_name)}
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
