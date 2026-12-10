<script lang="ts">
  import {
    ArrowLeft,
    CheckCircle2,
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
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    forkTurnCheckpoint,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    isDirtyWorkingTreeError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    setTurnCheckpointSettings,
    totalOmittedFiles,
    validateForkBranchName,
    type TurnCheckpointDiff,
    type TurnCheckpointFork,
    type TurnCheckpointForkMode,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    onMutated?: () => void;
  }

  let { repoPath, onMutated }: Props = $props();

  let captureEnabled = $state(false);
  let settingsLoading = $state(true);
  let settingsSaving = $state(false);
  let settingsError = $state<string | null>(null);

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let activeAction = $state<"rewind" | "fork" | null>(null);

  let rewindBusy = $state(false);
  let rewindError = $state<string | null>(null);
  let rewindNeedsForce = $state(false);
  let rewindForce = $state(false);
  let rewindResult = $state<TurnCheckpointRestore | null>(null);

  let forkMode = $state<TurnCheckpointForkMode>("branch");
  let forkBranch = $state("");
  let forkWorktreePath = $state("");
  let forkBusy = $state(false);
  let forkError = $state<string | null>(null);
  let forkResult = $state<TurnCheckpointFork | null>(null);

  let settingsGuard: AsyncGuard | null = null;
  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const forkBranchValidation = $derived(
    forkBranch.trim().length > 0 ? validateForkBranchName(forkBranch) : null,
  );

  function previousIdFor(turnId: string): string | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function resetActionState() {
    activeAction = null;
    rewindBusy = false;
    rewindError = null;
    rewindNeedsForce = false;
    rewindForce = false;
    rewindResult = null;
    forkBusy = false;
    forkError = null;
    forkResult = null;
  }

  function suggestedForkBranch(entry: TurnCheckpointSummary): string {
    const slug = entry.id.replace(/[^a-zA-Z0-9._-]+/g, "-").slice(0, 24) || shortHash(entry.commit);
    return `fork/${slug}`;
  }

  async function loadSettings() {
    settingsGuard?.cancel();
    const guard = createAsyncGuard();
    settingsGuard = guard;
    settingsLoading = true;
    settingsError = null;
    try {
      const settings = await getTurnCheckpointSettings();
      if (guard.isLive()) {
        captureEnabled = settings.enabled;
      }
    } catch (err) {
      if (guard.isLive()) settingsError = describeError(err, "history");
    } finally {
      if (guard.isLive()) settingsLoading = false;
    }
  }

  async function toggleCapture(next: boolean) {
    if (settingsSaving) return;
    const prev = captureEnabled;
    captureEnabled = next;
    settingsSaving = true;
    settingsError = null;
    try {
      const saved = await setTurnCheckpointSettings({ enabled: next });
      captureEnabled = saved.enabled;
    } catch (err) {
      captureEnabled = prev;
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
      const next = await listTurnCheckpoints(repoPath, 60);
      if (guard.isLive()) {
        listData = next;
        if (selected && !next.entries.some((entry) => entry.id === selected?.id)) {
          selected = null;
          diffData = null;
          resetActionState();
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
    resetActionState();
    forkBranch = suggestedForkBranch(entry);
    forkWorktreePath = "";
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
    resetActionState();
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function openRewindPanel() {
    if (activeAction === "rewind") {
      activeAction = null;
      return;
    }
    activeAction = "rewind";
    rewindError = null;
    rewindNeedsForce = false;
    rewindForce = false;
    rewindResult = null;
    forkError = null;
  }

  function openForkPanel() {
    if (activeAction === "fork") {
      activeAction = null;
      return;
    }
    activeAction = "fork";
    forkError = null;
    forkResult = null;
    rewindError = null;
    if (selected && !forkBranch.trim()) {
      forkBranch = suggestedForkBranch(selected);
    }
  }

  async function confirmRewind() {
    if (!repoPath || !selected || rewindBusy) return;
    rewindBusy = true;
    rewindError = null;
    rewindResult = null;
    try {
      const restored = await restoreTurnCheckpoint(repoPath, selected.ref_name, {
        force: rewindNeedsForce && rewindForce,
      });
      rewindResult = restored;
      activeAction = null;
      rewindNeedsForce = false;
      rewindForce = false;
      await refresh();
      onMutated?.();
    } catch (err) {
      if (isDirtyWorkingTreeError(err)) {
        rewindNeedsForce = true;
        rewindError =
          "Working tree has uncommitted changes. Enable overwrite below to replace them, or fork this checkpoint instead.";
      } else {
        rewindError = describeError(err, "history");
      }
    } finally {
      rewindBusy = false;
    }
  }

  async function submitFork(event: SubmitEvent) {
    event.preventDefault();
    if (!repoPath || !selected || forkBusy) return;
    const validation = validateForkBranchName(forkBranch);
    if (validation) {
      forkError = validation;
      return;
    }
    forkBusy = true;
    forkError = null;
    forkResult = null;
    try {
      const forked = await forkTurnCheckpoint(repoPath, selected.ref_name, forkBranch.trim(), {
        mode: forkMode,
        worktreePath:
          forkMode === "worktree" && forkWorktreePath.trim() ? forkWorktreePath.trim() : null,
      });
      forkResult = forked;
      activeAction = null;
      forkWorktreePath = "";
      onMutated?.();
    } catch (err) {
      forkError = describeError(err, "history");
    } finally {
      forkBusy = false;
    }
  }

  $effect(() => {
    void loadSettings();
    return () => {
      settingsGuard?.cancel();
    };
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
        if (activeAction !== null) {
          activeAction = null;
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
  <div class="shrink-0 bg-surface/40 px-2 py-1.5 space-y-1">
    <div class="flex items-center justify-between gap-2 min-w-0">
      <div class="min-w-0">
        <div class="text-micro font-medium text-textPrimary truncate">Turn checkpoints</div>
        <div class="text-micro text-textMuted truncate">
          {#if settingsLoading}
            Checking capture…
          {:else if captureEnabled}
            Capture on · opt-in active
          {:else}
            Capture off · opt-in
          {/if}
        </div>
      </div>
      <Toggle
        ariaLabel="Enable automatic turn checkpoints"
        checked={captureEnabled}
        disabled={settingsLoading || settingsSaving}
        onchange={(next) => void toggleCapture(next)}
      />
    </div>
    {#if settingsError}
      <div class="gp-notice text-micro!" data-tone="danger" role="alert">
        {settingsError}
      </div>
    {/if}
  </div>

  {#if !repoPath}
    <div class="p-3 text-textMuted text-micro">Open a repository to inspect agent turn checkpoints.</div>
  {:else if selected}
    <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 py-1.5">
      <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={backToList}>
        <ArrowLeft size={11} />
        <span>Turns</span>
      </button>
      <div class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          aria-expanded={activeAction === "rewind"}
          onclick={openRewindPanel}
        >
          <RotateCcw size={11} />
          <span>Rewind</span>
        </button>
        <button
          type="button"
          class="gp-btn text-micro!"
          data-size="sm"
          aria-expanded={activeAction === "fork"}
          onclick={openForkPanel}
        >
          <GitBranch size={11} />
          <span>Fork</span>
        </button>
      </div>
    </div>

    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
      <div class="space-y-1">
        <div class="font-medium text-text break-words">{selected.label || selected.id}</div>
        <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-micro font-mono text-textMuted">
          <span>
            {#if diffData}
              {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
            {:else}
              {shortHash(selected.commit)}
            {/if}
          </span>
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

      {#if activeAction === "rewind"}
        <div
          class="rounded border border-border bg-surface/80 p-2 space-y-2 text-micro"
          role="region"
          aria-label="Rewind checkpoint confirmation"
        >
          <div class="font-medium text-textPrimary">Rewind working tree to this turn?</div>
          <p class="text-textMuted leading-snug">
            Restores tracked files and index while staying on your current branch. A safety snapshot is
            automatically saved under <code class="font-mono">refs/gitpulse/ops/*</code> so you can undo this
            restore.
          </p>

          {#if rewindError}
            <div class="gp-notice flex-col! items-start! space-y-1.5 text-micro!" data-tone="danger" role="alert">
              <div class="break-words">{rewindError}</div>
              {#if rewindNeedsForce}
                <button type="button" class="gp-btn text-micro!" data-size="sm" onclick={openForkPanel}>
                  <GitBranch size={11} />
                  <span>Fork instead</span>
                </button>
              {/if}
            </div>
          {/if}

          {#if rewindNeedsForce}
            <Checkbox
              label="Overwrite uncommitted changes"
              description="Replace modified tracked files in the working tree."
              checked={rewindForce}
              disabled={rewindBusy}
              onchange={(next) => (rewindForce = next)}
            />
          {/if}

          <div class="flex flex-wrap items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={rewindBusy}
              onclick={() => (activeAction = null)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-variant={rewindNeedsForce ? "danger" : "primary"}
              disabled={rewindBusy || (rewindNeedsForce && !rewindForce)}
              onclick={() => void confirmRewind()}
            >
              {#if rewindBusy}
                Rewinding…
              {:else if rewindNeedsForce}
                Force rewind
              {:else}
                Confirm rewind
              {/if}
            </button>
          </div>
        </div>
      {/if}

      {#if activeAction === "fork"}
        <form
          class="rounded border border-border bg-surface/80 p-2 space-y-2 text-micro"
          aria-label="Fork checkpoint form"
          onsubmit={(event) => void submitFork(event)}
        >
          <div class="font-medium text-textPrimary">Fork checkpoint</div>

          <div class="gp-segmented p-0.5! flex w-full" role="group" aria-label="Fork target">
            <button
              type="button"
              class="gp-seg-btn flex-1 px-1.5! text-micro"
              aria-pressed={forkMode === "branch"}
              data-active={forkMode === "branch" ? "true" : "false"}
              disabled={forkBusy}
              onclick={() => (forkMode = "branch")}
            >
              New branch
            </button>
            <button
              type="button"
              class="gp-seg-btn flex-1 px-1.5! text-micro"
              aria-pressed={forkMode === "worktree"}
              data-active={forkMode === "worktree" ? "true" : "false"}
              disabled={forkBusy}
              onclick={() => (forkMode = "worktree")}
            >
              New worktree
            </button>
          </div>

          <div class="space-y-1">
            <label class="block text-textMuted" for="turn-fork-branch">Branch name</label>
            <input
              id="turn-fork-branch"
              bind:value={forkBranch}
              type="text"
              placeholder="fork/turn-branch"
              disabled={forkBusy}
              class="w-full min-w-0 rounded border border-border bg-background px-2 py-1 font-mono text-micro text-text outline-none focus:border-accent"
            />
            {#if forkBranchValidation}
              <div class="text-danger">{forkBranchValidation}</div>
            {/if}
          </div>

          {#if forkMode === "worktree"}
            <div class="space-y-1">
              <label class="block text-textMuted" for="turn-fork-worktree-path">
                Worktree path (optional)
              </label>
              <input
                id="turn-fork-worktree-path"
                bind:value={forkWorktreePath}
                type="text"
                placeholder="Defaults to sibling directory"
                disabled={forkBusy}
                class="w-full min-w-0 rounded border border-border bg-background px-2 py-1 font-mono text-micro text-text outline-none focus:border-accent"
              />
            </div>
          {/if}

          {#if forkError}
            <div class="gp-notice text-micro! break-words" data-tone="danger" role="alert">
              {forkError}
            </div>
          {/if}

          <div class="flex flex-wrap items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={forkBusy}
              onclick={() => (activeAction = null)}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="gp-btn text-micro!"
              data-size="sm"
              data-variant="primary"
              disabled={forkBusy || !forkBranch.trim() || forkBranchValidation !== null}
            >
              {#if forkBusy}
                Forking…
              {:else if forkMode === "worktree"}
                Create worktree
              {:else}
                Create branch
              {/if}
            </button>
          </div>
        </form>
      {/if}

      {#if rewindResult}
        <div
          class="rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro space-y-0.5"
          role="status"
        >
          <div class="flex items-center gap-1 font-medium text-textPrimary">
            <CheckCircle2 size={12} class="text-ok shrink-0" />
            <span>Working tree rewound</span>
          </div>
          <div class="text-textMuted break-all">
            Safety snapshot: <code class="font-mono text-text">{rewindResult.op_snapshot_ref}</code>
          </div>
        </div>
      {/if}

      {#if forkResult}
        <div
          class="rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro space-y-0.5"
          role="status"
        >
          <div class="flex items-center gap-1 font-medium text-textPrimary">
            <CheckCircle2 size={12} class="text-ok shrink-0" />
            <span>
              {forkResult.mode === "worktree" ? "Worktree created" : "Branch created"}:
              <code class="font-mono">{forkResult.branch}</code>
            </span>
          </div>
          {#if forkResult.worktree_path}
            <div class="text-textMuted font-mono break-all">{forkResult.worktree_path}</div>
          {/if}
        </div>
      {/if}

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
        <div class="flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
          <History size={16} />
          <span>{listData?.entries.length ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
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
