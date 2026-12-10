<script lang="ts">
  import {
    AlertTriangle,
    CheckCircle2,
    Filter,
    FolderGit2,
    GitBranch,
    GitFork,
    History,
    RefreshCw,
    RotateCcw,
    ShieldAlert,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { shortHash } from "../format";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { describeError } from "../ui/copy/describeFailure";
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    forkTurnCheckpoint,
    formatOmissionSummary,
    formatRelativeTurnTime,
    getTurnCheckpointSettings,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    setTurnCheckpointSettings,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointFork,
    type TurnCheckpointList,
    type TurnCheckpointRestore,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import {
    buildTurnTimelineLanes,
    extractTimelineFilterOptions,
    isDirtyWorkingTreeError,
    previousTurnIdFor,
    suggestForkBranchName,
    suggestForkWorktreePath,
    validateForkBranchName,
  } from "../diff/turnTimeline";

  const CHECKPOINT_FETCH_LIMIT = 200;
  const VISIBLE_LANES_STEP = 12;
  const VISIBLE_NODES_PER_LANE = 30;

  const repoPath = $derived($currentRepoPath);

  let captureEnabled = $state(false);
  let settingsLoading = $state(false);
  let settingsSaving = $state(false);
  let settingsError = $state<string | null>(null);

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);

  let query = $state("");
  let branchFilter = $state("");
  let sessionFilter = $state("");
  let visibleLaneCount = $state(VISIBLE_LANES_STEP);
  let expandedLaneNodes = $state<Record<string, number>>({});

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(true);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  // Rewind action state
  let rewindOpen = $state(false);
  let rewindForce = $state(false);
  let rewindNeedsForce = $state(false);
  let rewindBusy = $state(false);
  let rewindError = $state<string | null>(null);
  let rewindResult = $state<TurnCheckpointRestore | null>(null);

  // Fork action state
  let forkOpen = $state(false);
  let forkMode = $state<"branch" | "worktree">("branch");
  let forkBranchName = $state("");
  let forkWorktreePath = $state("");
  let forkPathTouched = $state(false);
  let forkBusy = $state(false);
  let forkError = $state<string | null>(null);
  let forkResult = $state<TurnCheckpointFork | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let settingsGuard: AsyncGuard | null = null;

  const filterOptions = $derived(extractTimelineFilterOptions(listData?.entries ?? []));
  const lanes = $derived(
    buildTurnTimelineLanes(listData?.entries ?? [], {
      branch: branchFilter || null,
      sessionId: sessionFilter || null,
      query,
    }),
  );
  const visibleLanes = $derived(lanes.slice(0, visibleLaneCount));
  const previousTurnId = $derived(
    selected ? previousTurnIdFor(lanes, listData?.entries ?? [], selected.id) : null,
  );
  const forkBranchValidation = $derived(
    forkOpen ? validateForkBranchName(forkBranchName) : null,
  );
  const forkWorktreeValidation = $derived(
    forkOpen && forkMode === "worktree" && !forkWorktreePath.trim()
      ? "Enter a target directory path for the linked worktree."
      : null,
  );

  async function loadSettings() {
    settingsGuard?.cancel();
    const guard = createAsyncGuard();
    settingsGuard = guard;
    settingsLoading = true;
    settingsError = null;
    try {
      const next = await getTurnCheckpointSettings();
      if (guard.isLive()) captureEnabled = next.enabled;
    } catch (err) {
      if (guard.isLive()) settingsError = describeError(err, "settings");
    } finally {
      if (guard.isLive()) settingsLoading = false;
    }
  }

  async function toggleCapture(nextEnabled: boolean) {
    if (settingsSaving) return;
    const previous = captureEnabled;
    captureEnabled = nextEnabled;
    settingsSaving = true;
    settingsError = null;
    try {
      const saved = await setTurnCheckpointSettings({ enabled: nextEnabled });
      captureEnabled = saved.enabled;
    } catch (err) {
      captureEnabled = previous;
      settingsError = describeError(err, "settings");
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
      const next = await listTurnCheckpoints(repoPath, CHECKPOINT_FETCH_LIMIT);
      if (guard.isLive()) {
        listData = next;
        if (selected) {
          const stillThere = next.entries.find((entry) => entry.id === selected?.id) ?? null;
          if (!stillThere) {
            selected = null;
            diffData = null;
            diffError = null;
          } else {
            selected = stillThere;
          }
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
    const prevId = previousTurnIdFor(lanes, listData?.entries ?? [], selected.id);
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

  function resetActionBars() {
    rewindOpen = false;
    rewindForce = false;
    rewindNeedsForce = false;
    rewindError = null;
    forkOpen = false;
    forkError = null;
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    resetActionBars();
    rewindResult = null;
    forkResult = null;
    const prevId = previousTurnIdFor(lanes, listData?.entries ?? [], entry.id);
    const hasPrev = prevId !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    if (!hasPrev && entry.parent === null) {
      diffLoading = false;
      return;
    }
    void loadDiffForSelected(hasPrev);
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function openRewindBar() {
    if (!selected) return;
    forkOpen = false;
    forkError = null;
    rewindOpen = !rewindOpen;
    rewindForce = false;
    rewindNeedsForce = false;
    rewindError = null;
  }

  async function confirmRewind() {
    if (!repoPath || !selected || rewindBusy) return;
    rewindBusy = true;
    rewindError = null;
    try {
      const restored = await restoreTurnCheckpoint(repoPath, selected.ref_name, {
        force: rewindForce,
      });
      rewindResult = restored;
      rewindOpen = false;
      rewindForce = false;
      rewindNeedsForce = false;
      void refresh();
    } catch (err) {
      const msg = describeError(err, "history");
      rewindError = msg;
      if (isDirtyWorkingTreeError(msg)) {
        rewindNeedsForce = true;
      }
    } finally {
      rewindBusy = false;
    }
  }

  function openForkBar(mode: "branch" | "worktree" = "branch") {
    if (!selected || !repoPath) return;
    rewindOpen = false;
    rewindError = null;
    if (forkOpen && forkMode === mode) {
      forkOpen = false;
      return;
    }
    forkOpen = true;
    forkMode = mode;
    forkError = null;
    const suggestedBranch = suggestForkBranchName(selected);
    forkBranchName = suggestedBranch;
    forkWorktreePath = suggestForkWorktreePath(repoPath, suggestedBranch);
    forkPathTouched = false;
  }

  function onForkBranchInput(nextValue: string) {
    forkBranchName = nextValue;
    if (!forkPathTouched && repoPath) {
      forkWorktreePath = suggestForkWorktreePath(repoPath, nextValue);
    }
  }

  async function confirmFork() {
    if (!repoPath || !selected || forkBusy) return;
    const branchErr = validateForkBranchName(forkBranchName);
    if (branchErr) {
      forkError = branchErr;
      return;
    }
    const wtPath = forkMode === "worktree" ? forkWorktreePath.trim() : null;
    if (forkMode === "worktree" && !wtPath) {
      forkError = "Enter a target directory path for the linked worktree.";
      return;
    }
    forkBusy = true;
    forkError = null;
    try {
      const created = await forkTurnCheckpoint(
        repoPath,
        selected.ref_name,
        forkBranchName.trim(),
        { worktreePath: wtPath },
      );
      forkResult = created;
      forkOpen = false;
    } catch (err) {
      forkError = describeError(err, "branch");
    } finally {
      forkBusy = false;
    }
  }

  function switchToForkedWorktree(path: string) {
    void repoStore.openRepo(path);
  }

  function laneNodeLimit(laneKey: string): number {
    return expandedLaneNodes[laneKey] ?? VISIBLE_NODES_PER_LANE;
  }

  function expandLaneNodes(laneKey: string) {
    expandedLaneNodes = {
      ...expandedLaneNodes,
      [laneKey]: laneNodeLimit(laneKey) + VISIBLE_NODES_PER_LANE,
    };
  }

  $effect(() => {
    void loadSettings();
    return () => {
      settingsGuard?.cancel();
    };
  });

  $effect(() => {
    void repoPath;
    selected = null;
    diffData = null;
    diffError = null;
    rewindResult = null;
    forkResult = null;
    resetActionBars();
    branchFilter = "";
    sessionFilter = "";
    query = "";
    visibleLaneCount = VISIBLE_LANES_STEP;
    expandedLaneNodes = {};
    listData = null;
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta">
  <!-- Header bar: opt-in toggle, branch/session filters, search, refresh -->
  <div class="shrink-0 flex flex-wrap items-center justify-between gap-2 bg-surface/60 px-3 py-2">
    <div class="flex flex-wrap items-center gap-3">
      <div class="flex items-center gap-2">
        <Toggle
          id="turn-checkpoint-capture-toggle"
          ariaLabel="Capture agent turn checkpoints"
          checked={captureEnabled}
          disabled={settingsLoading || settingsSaving}
          onchange={(next) => void toggleCapture(next)}
        />
        <label
          for="turn-checkpoint-capture-toggle"
          class="text-micro font-medium text-text cursor-pointer select-none"
        >
          Capture turn checkpoints
        </label>
        <span class="gp-chip text-micro" data-tone={captureEnabled ? "ok" : "neutral"}>
          {captureEnabled ? "On" : "Off"}
        </span>
      </div>

      {#if listData && listData.entries.length > 0}
        <div class="flex flex-wrap items-center gap-1.5">
          <select
            aria-label="Filter timeline by branch"
            class="gp-select text-micro"
            bind:value={branchFilter}
          >
            <option value="">All branches ({filterOptions.branches.length})</option>
            {#each filterOptions.branches as branch (branch)}
              <option value={branch}>{branch}</option>
            {/each}
          </select>

          <select
            aria-label="Filter timeline by session"
            class="gp-select text-micro"
            bind:value={sessionFilter}
          >
            <option value="">All sessions ({filterOptions.sessions.length})</option>
            {#each filterOptions.sessions as session (session)}
              <option value={session}>{session.length > 18 ? `${session.slice(0, 18)}…` : session}</option>
            {/each}
          </select>
        </div>
      {/if}
    </div>

    <div class="flex items-center gap-2">
      <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={query}
          type="text"
          placeholder="Filter turns…"
          aria-label="Filter turn checkpoints"
          class="w-36 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
        />
      </div>

      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Refresh turn checkpoints"
        title="Refresh turn checkpoints"
        disabled={loading || !repoPath}
        onclick={() => void refresh()}
      >
        <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
      </button>
    </div>
  </div>

  {#if settingsError}
    <div class="gp-notice mx-3 mt-2" data-tone="danger" role="alert">
      Couldn't update turn checkpoint capture setting: {settingsError}
    </div>
  {/if}

  {#if !repoPath}
    <div class="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-textMuted">
      <History size={20} />
      <div class="text-meta font-medium text-text">No repository open</div>
      <div class="text-micro">Open a repository to inspect its agent turn checkpoint timeline.</div>
    </div>
  {:else}
    <!-- Split layout: Swimlane timeline (top) + Detail pane (bottom) -->
    <div class="flex flex-1 flex-col min-h-0 overflow-hidden gap-1">
      <!-- Top pane: Visual Swimlane Timeline -->
      <div class="flex-1 min-h-[160px] overflow-y-auto p-3 space-y-3">
        {#if loading && !listData}
          <div class="py-6 text-center text-micro text-textMuted">Loading turn checkpoints…</div>
        {:else if loadError}
          <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
            <div>{loadError}</div>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>
              Try again
            </button>
          </div>
        {:else if lanes.length === 0}
          <div class="flex flex-col items-center justify-center gap-2 py-8 text-center text-micro text-textMuted">
            <History size={20} />
            {#if listData && listData.entries.length > 0}
              <div class="text-meta font-medium text-text">No checkpoints match the active filters.</div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => {
                  branchFilter = "";
                  sessionFilter = "";
                  query = "";
                }}
              >
                Clear filters
              </button>
            {:else if !captureEnabled}
              <div class="text-meta font-medium text-text">Turn checkpoint capture is off</div>
              <div class="max-w-md">
                Turn on <span class="font-medium text-text">Capture turn checkpoints</span> above to snapshot tracked and safe untracked files at each agent turn boundary under <code>refs/gitpulse/turns/</code>.
              </div>
            {:else}
              <div class="text-meta font-medium text-text">No turn checkpoints recorded yet</div>
              <div class="max-w-md">
                Agent turn snapshots will appear here grouped by branch and session as turns complete.
              </div>
            {/if}
          </div>
        {:else}
          {#each visibleLanes as lane (lane.key)}
            {@const nodeCap = laneNodeLimit(lane.key)}
            {@const hiddenCount = Math.max(0, lane.nodes.length - nodeCap)}
            {@const renderedNodes = hiddenCount > 0 ? lane.nodes.slice(hiddenCount) : lane.nodes}
            <section
              class="rounded-md border border-border/65 bg-surface/40 p-2.5 space-y-2"
              aria-label="Timeline track {lane.branchLabel} session {lane.sessionLabel}"
            >
              <div class="flex flex-wrap items-center justify-between gap-2 text-micro">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="inline-flex items-center gap-1 font-mono font-medium text-text">
                    <GitBranch size={11} class="text-accent shrink-0" />
                    <span class="truncate">{lane.branchLabel}</span>
                  </span>
                  <span class="gp-chip" data-tone="neutral" title="Session {lane.sessionLabel}">
                    {lane.sessionId ? lane.sessionId.slice(0, 10) : lane.sessionLabel}
                  </span>
                </div>
                <span class="font-mono text-textMuted shrink-0">
                  {lane.nodes.length} {lane.nodes.length === 1 ? "turn" : "turns"}
                </span>
              </div>

              <!-- Horizontal chronological track -->
              <div class="overflow-x-auto pb-1">
                <div class="inline-flex items-center min-w-full">
                  {#if hiddenCount > 0}
                    <button
                      type="button"
                      class="gp-btn shrink-0 mr-2 text-micro!"
                      data-size="sm"
                      onclick={() => expandLaneNodes(lane.key)}
                    >
                      +{hiddenCount} earlier
                    </button>
                  {/if}

                  {#each renderedNodes as node, idx (node.entry.id)}
                    {@const entry = node.entry}
                    {@const omitted = totalOmittedFiles(entry.omissions)}
                    {@const hasOmissions = omitted > 0 || Boolean(entry.omissions.wholesale)}
                    {@const isSelected = selected?.id === entry.id}
                    {#if idx > 0}
                      <div
                        class="h-0.5 w-6 shrink-0 rounded-full {node.continuesParent
                          ? 'bg-accent/65'
                          : 'bg-border/65'}"
                        aria-hidden="true"
                      ></div>
                    {/if}

                    <button
                      type="button"
                      aria-pressed={isSelected}
                      class="group shrink-0 w-52 rounded-md border px-2.5 py-2 text-left transition-colors space-y-1 {isSelected
                        ? 'border-accent bg-accent/10 ring-1 ring-accent/40'
                        : 'border-border/65 bg-background/80 hover:border-accent/65'}"
                      onclick={() => selectTurn(entry)}
                    >
                      <div class="flex items-center justify-between gap-1.5 text-micro font-mono text-textMuted">
                        <span class="inline-flex items-center gap-1.5">
                          <span
                            class="h-2 w-2 rounded-full shrink-0 {isSelected
                              ? 'bg-accent'
                              : hasOmissions
                                ? 'bg-warn'
                                : 'bg-ok'}"
                          ></span>
                          <span>{shortHash(entry.commit)}</span>
                        </span>
                        <span class="shrink-0">{formatRelativeTurnTime(entry.created_at)}</span>
                      </div>

                      <div class="text-micro font-medium text-text truncate" title={entry.label || entry.id}>
                        {entry.label || entry.id}
                      </div>

                      <div class="flex items-center justify-between gap-1.5 text-micro font-mono text-textMuted">
                        <span>{entry.files} {entry.files === 1 ? "file" : "files"}</span>
                        <span class="inline-flex items-center gap-1" title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}>
                          {#if hasOmissions}
                            <span
                              class="inline-flex items-center gap-0.5 text-warn"
                              title="Checkpoint has omitted files"
                            >
                              <ShieldAlert size={10} />
                              {#if omitted > 0}!{omitted}{/if}
                            </span>
                          {/if}
                          {#if !entry.stats_complete}~{/if}<span class="text-ok">+{entry.additions}</span>
                          <span class="text-danger">−{entry.deletions}</span>
                        </span>
                      </div>
                    </button>
                  {/each}
                </div>
              </div>
            </section>
          {/each}

          {#if lanes.length > visibleLanes.length}
            <div class="flex justify-center pt-1">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => {
                  visibleLaneCount += VISIBLE_LANES_STEP;
                }}
              >
                Show more tracks ({lanes.length - visibleLanes.length} remaining)
              </button>
            </div>
          {/if}

          {#if listData?.truncated}
            <div class="text-center text-micro text-textMuted">
              Showing {listData.entries.length} of {listData.total} stored checkpoints.
            </div>
          {/if}
        {/if}
      </div>

      <!-- Bottom pane: Selected Checkpoint Detail, Diff, Rewind, and Fork -->
      <div class="flex-1 min-h-[200px] overflow-y-auto bg-background/40 p-3 space-y-2.5">
        {#if !selected}
          <div class="flex h-full flex-col items-center justify-center gap-1.5 text-center text-micro text-textMuted">
            <History size={16} />
            <span>Select a checkpoint node on the timeline to inspect its diff, rewind, or fork.</span>
          </div>
        {:else}
          <!-- Detail header & primary actions -->
          <div class="flex flex-wrap items-start justify-between gap-2">
            <div class="min-w-0 space-y-1">
              <div class="font-medium text-text break-words">{selected.label || selected.id}</div>
              <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-micro font-mono text-textMuted">
                <span>{formatRelativeTurnTime(selected.created_at)}</span>
                {#if selected.branch}
                  <span class="inline-flex items-center gap-1">
                    <GitBranch size={10} />
                    {selected.branch}
                  </span>
                {/if}
                {#if selected.session_id}
                  <span class="gp-chip" data-tone="neutral" title="Session {selected.session_id}">
                    {selected.session_id.slice(0, 10)}
                  </span>
                {/if}
                {#if selected.event}
                  <span>{selected.event}</span>
                {/if}
                <span>
                  {#if diffData}
                    {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
                  {:else}
                    {shortHash(selected.commit)}
                  {/if}
                </span>
                <span title={selected.stats_complete ? undefined : "Stats truncated at capture limit"}>
                  {selected.files} {selected.files === 1 ? "file" : "files"} ·
                  {#if !selected.stats_complete}~{/if}<span class="text-ok">+{selected.additions}</span>
                  <span class="text-danger">−{selected.deletions}</span>
                </span>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-1.5 shrink-0">
              {#if previousTurnId && selected.parent !== null}
                <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Diff base">
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    aria-pressed={againstPrevious}
                    data-active={againstPrevious ? "true" : "false"}
                    onclick={() => setCompareMode(true)}
                  >
                    Previous turn
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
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
                class="gp-btn text-micro!"
                data-size="sm"
                aria-expanded={rewindOpen}
                onclick={openRewindBar}
              >
                <RotateCcw size={11} />
                <span>Rewind</span>
              </button>

              <button
                type="button"
                class="gp-btn text-micro!"
                data-size="sm"
                aria-expanded={forkOpen}
                onclick={() => openForkBar("branch")}
              >
                <GitFork size={11} />
                <span>Fork</span>
              </button>

              <button
                type="button"
                class="gp-btn text-micro!"
                data-size="sm"
                onclick={() => openForkBar("worktree")}
              >
                <FolderGit2 size={11} />
                <span>Fork to worktree</span>
              </button>
            </div>
          </div>

          <!-- Rewind success banner -->
          {#if rewindResult}
            <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="ok" role="status">
              <div class="flex items-center gap-1.5 text-micro">
                <CheckCircle2 size={13} class="shrink-0" />
                <span>
                  Restored working tree to <code>{shortHash(rewindResult.commit)}</code>. Pre-restore safety snapshot saved at
                  <code>{rewindResult.op_snapshot_ref}</code> (#{rewindResult.op_snapshot_seq}).
                </span>
              </div>
            </div>
          {/if}

          <!-- Fork success banner -->
          {#if forkResult}
            <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="ok" role="status">
              <div class="flex items-center gap-1.5 text-micro">
                <CheckCircle2 size={13} class="shrink-0" />
                {#if forkResult.worktree_path}
                  <span>
                    Forked <code>{shortHash(forkResult.commit)}</code> into branch <code>{forkResult.branch_name}</code> at
                    <code>{forkResult.worktree_path}</code>.
                  </span>
                {:else}
                  <span>
                    Created branch <code>{forkResult.branch_name}</code> at checkpoint <code>{shortHash(forkResult.commit)}</code> without modifying the active working tree.
                  </span>
                {/if}
              </div>
              {#if forkResult.worktree_path}
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  onclick={() => switchToForkedWorktree(forkResult!.worktree_path!)}
                >
                  Switch to worktree
                </button>
              {/if}
            </div>
          {/if}

          <!-- Inline Rewind Confirmation Bar -->
          {#if rewindOpen}
            <div class="rounded-md border border-warn/35 bg-warn/10 p-2.5 space-y-2 text-micro">
              <div class="flex items-start gap-2">
                <AlertTriangle size={14} class="text-warn shrink-0 mt-0.5" />
                <div class="space-y-1">
                  <div class="font-medium text-text">
                    Rewind tracked files to checkpoint {shortHash(selected.commit)}?
                  </div>
                  <div class="text-textMuted">
                    Your current branch stays attached and GitPulse automatically records a pre-restore safety snapshot under
                    <code>refs/gitpulse/ops/*</code> before updating the working tree.
                  </div>
                </div>
              </div>

              {#if rewindError}
                <div class="gp-notice" data-tone="danger" role="alert">{rewindError}</div>
              {/if}

              {#if rewindNeedsForce}
                <Checkbox
                  label="Overwrite uncommitted changes in the working tree"
                  description="Passes force=true to replace dirty tracked files after recording the safety snapshot."
                  checked={rewindForce}
                  onchange={(next) => {
                    rewindForce = next;
                  }}
                />
              {/if}

              <div class="flex items-center justify-end gap-2">
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  disabled={rewindBusy}
                  onclick={() => {
                    rewindOpen = false;
                    rewindError = null;
                  }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  data-variant="primary"
                  disabled={rewindBusy || (rewindNeedsForce && !rewindForce)}
                  onclick={() => void confirmRewind()}
                >
                  {rewindBusy ? "Rewinding…" : rewindForce ? "Overwrite & Rewind" : "Confirm Rewind"}
                </button>
              </div>
            </div>
          {/if}

          <!-- Inline Fork Bar -->
          {#if forkOpen}
            <div class="rounded-md border border-border bg-surface/70 p-2.5 space-y-2.5 text-micro">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="font-medium text-text">
                  Fork checkpoint {shortHash(selected.commit)} without mutating the active working tree
                </div>
                <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Fork target">
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    aria-pressed={forkMode === "branch"}
                    data-active={forkMode === "branch" ? "true" : "false"}
                    onclick={() => {
                      forkMode = "branch";
                      forkError = null;
                    }}
                  >
                    New branch
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    aria-pressed={forkMode === "worktree"}
                    data-active={forkMode === "worktree" ? "true" : "false"}
                    onclick={() => {
                      forkMode = "worktree";
                      forkError = null;
                    }}
                  >
                    Linked worktree
                  </button>
                </div>
              </div>

              <div class="grid gap-2 sm:grid-cols-2">
                <label class="space-y-1">
                  <span class="block text-textMuted">Branch name</span>
                  <input
                    type="text"
                    value={forkBranchName}
                    oninput={(e) => onForkBranchInput((e.currentTarget as HTMLInputElement).value)}
                    placeholder="turn/experiment"
                    aria-label="Fork branch name"
                    class="w-full rounded border border-border bg-background px-2 py-1 font-mono text-micro text-text outline-none focus:border-accent"
                  />
                </label>

                {#if forkMode === "worktree"}
                  <label class="space-y-1">
                    <span class="block text-textMuted">Worktree directory path</span>
                    <input
                      type="text"
                      value={forkWorktreePath}
                      oninput={(e) => {
                        forkWorktreePath = (e.currentTarget as HTMLInputElement).value;
                        forkPathTouched = true;
                      }}
                      placeholder="/path/to/new-worktree"
                      aria-label="Fork worktree path"
                      class="w-full rounded border border-border bg-background px-2 py-1 font-mono text-micro text-text outline-none focus:border-accent"
                    />
                  </label>
                {/if}
              </div>

              {#if forkBranchValidation || forkWorktreeValidation || forkError}
                <div class="gp-notice" data-tone="danger" role="alert">
                  {forkError ?? forkBranchValidation ?? forkWorktreeValidation}
                </div>
              {/if}

              <div class="flex items-center justify-end gap-2">
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  disabled={forkBusy}
                  onclick={() => {
                    forkOpen = false;
                    forkError = null;
                  }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  data-variant="primary"
                  disabled={forkBusy || Boolean(forkBranchValidation) || Boolean(forkWorktreeValidation)}
                  onclick={() => void confirmFork()}
                >
                  {forkBusy
                    ? "Forking…"
                    : forkMode === "worktree"
                      ? "Create worktree"
                      : "Create branch"}
                </button>
              </div>
            </div>
          {/if}

          <!-- Omission warnings -->
          {#if totalOmittedFiles(selected.omissions) > 0 || selected.omissions.wholesale}
            <div class="rounded border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro space-y-0.5">
              <div class="flex items-center gap-1 font-medium text-text">
                <ShieldAlert size={12} class="text-warn shrink-0" />
                <span>Checkpoint omissions</span>
              </div>
              {#each formatOmissionSummary(selected.omissions) as note (note)}
                <div class="text-textMuted">{note}</div>
              {/each}
            </div>
          {/if}

          <!-- Diff content -->
          {#if !previousTurnId && selected.parent === null}
            <div class="rounded border border-border px-2.5 py-2 text-micro text-textMuted">
              Initial checkpoint has no parent commit or earlier turn to diff against.
            </div>
          {:else if diffLoading}
            <div class="py-3 text-micro text-textMuted">Loading turn diff…</div>
          {:else if diffError}
            <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
              <div>{diffError}</div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => void loadDiffForSelected(againstPrevious)}
              >
                Try again
              </button>
            </div>
          {:else if diffData}
            <UnifiedPatchView
              patch={diffData.patch}
              truncated={diffData.truncated}
              redacted={diffData.redacted}
              defaultExpandLimit={6}
              emptyMessage="No textual diff recorded for this turn."
            />
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</div>
