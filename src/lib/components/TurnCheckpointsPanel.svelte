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
    X,
  } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut, cardScale } from "../ui/transitions";
  import Checkbox from "./Checkbox.svelte";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    isDirtyWorktreeError,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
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

  let listData = $state<TurnCheckpointList | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let restoreTarget = $state<TurnCheckpointSummary | null>(null);
  let restoring = $state(false);
  let restoreError = $state<string | null>(null);
  let dirtyWorktreeWarning = $state<string | null>(null);
  let forceOverwrite = $state(false);
  let restoreReceipt = $state<TurnCheckpointRestore | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const restoreOmissionCount = $derived(
    restoreTarget ? totalOmittedFiles(restoreTarget.omissions) : 0,
  );
  const needsForceConfirmation = $derived(dirtyWorktreeWarning !== null && !forceOverwrite);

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
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    void loadDiffForSelected(comparePrev);
  }

  function openRestoreModal(entry: TurnCheckpointSummary, event?: MouseEvent) {
    event?.stopPropagation();
    restoreTarget = entry;
    restoring = false;
    restoreError = null;
    dirtyWorktreeWarning = null;
    forceOverwrite = false;
  }

  function closeRestoreModal() {
    if (restoring) return;
    restoreTarget = null;
    restoreError = null;
    dirtyWorktreeWarning = null;
    forceOverwrite = false;
  }

  async function confirmRestore() {
    if (!repoPath || !restoreTarget || restoring) return;
    if (needsForceConfirmation) return;
    const target = restoreTarget;
    const force = dirtyWorktreeWarning !== null && forceOverwrite;
    restoring = true;
    restoreError = null;
    try {
      const receipt = await restoreTurnCheckpoint(repoPath, target.ref_name, { force });
      restoreReceipt = receipt;
      restoreTarget = null;
      dirtyWorktreeWarning = null;
      forceOverwrite = false;
      void refresh();
    } catch (err) {
      if (isDirtyWorktreeError(err)) {
        dirtyWorktreeWarning =
          "Working tree has uncommitted changes. Check below to overwrite local edits. A pre-restore snapshot will be created first.";
        restoreError = null;
      } else {
        restoreError = describeError(err, "history");
      }
    } finally {
      restoring = false;
    }
  }

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
    restoreTarget = null;
    restoreReceipt = null;
    restoreError = null;
    dirtyWorktreeWarning = null;
    forceOverwrite = false;
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    if (!selected && !restoreTarget) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (restoreTarget) {
          closeRestoreModal();
        } else if (selected) {
          backToList();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden text-meta">
  {#if restoreReceipt}
    <div
      class="shrink-0 mx-2 mt-1.5 rounded border border-ok/35 bg-ok/10 px-2 py-1.5 text-micro flex items-start justify-between gap-2"
      role="status"
      data-testid="turn-restore-receipt"
    >
      <div class="flex items-start gap-1.5 min-w-0">
        <CheckCircle2 size={12} class="text-ok shrink-0 mt-0.5" />
        <div class="min-w-0 space-y-0.5">
          <div class="font-medium text-textPrimary">
            Restored checkpoint <span class="font-mono">{shortHash(restoreReceipt.commit)}</span>{restoreReceipt.forced ? " (forced)" : ""}
          </div>
          <div class="text-textMuted break-all">
            Pre-restore snapshot: <code class="font-mono text-textPrimary">{restoreReceipt.op_snapshot_ref}</code>
          </div>
        </div>
      </div>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Dismiss restore receipt"
        onclick={() => (restoreReceipt = null)}
      >
        <X size={11} />
      </button>
    </div>
  {/if}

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
        <button
          type="button"
          class="gp-btn text-micro! shrink-0"
          data-size="sm"
          data-testid="turn-detail-restore-btn"
          onclick={(event) => selected && openRestoreModal(selected, event)}
        >
          <RotateCcw size={11} />
          <span>Restore…</span>
        </button>
      </div>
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
          <div class="w-full rounded border border-border/65 bg-background/60 px-2 py-1.5 hover:border-accent/65 transition-colors space-y-1.5">
            <button
              type="button"
              class="w-full text-left space-y-1"
              onclick={() => selectTurn(entry)}
            >
              <div class="flex items-start justify-between gap-1.5">
                <span class="text-micro font-medium text-text line-clamp-2">{entry.label || entry.id}</span>
                <span class="shrink-0 font-mono text-micro text-textMuted">{formatRelativeTurnTime(entry.created_at)}</span>
              </div>
              <div class="flex items-center gap-1.5 text-micro font-mono text-textMuted">
                {#if entry.branch}
                  <span class="truncate rounded border border-border/65 bg-surface px-1 py-0.25 text-textPrimary">
                    {entry.branch}
                  </span>
                  <span>·</span>
                {/if}
                <span class="shrink-0">{entry.files} {entry.files === 1 ? "file" : "files"}</span>
              </div>
            </button>
            <div class="flex items-center justify-between gap-1.5">
              <span class="shrink-0 flex items-center gap-1.5 text-micro font-mono" title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}>
                {#if omitted > 0}
                  <span class="text-warn" title="{omitted} omitted files">!{omitted}</span>
                {/if}
                {#if !entry.stats_complete}~{/if}<span class="text-ok">+{entry.additions}</span>
                <span class="text-danger">−{entry.deletions}</span>
              </span>
              <button
                type="button"
                class="gp-btn text-micro!"
                data-size="sm"
                data-testid="turn-row-restore-btn"
                onclick={(event) => openRestoreModal(entry, event)}
              >
                Restore…
              </button>
            </div>
          </div>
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

{#if restoreTarget}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="restore-turn-modal-title"
    tabindex="-1"
    onclick={(event) => event.target === event.currentTarget && closeRestoreModal()}
    onkeydown={(event) => event.key === "Escape" && closeRestoreModal()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/55 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
    data-testid="turn-restore-modal"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      class="w-full max-w-md gp-card shadow-float rounded-xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-4 pt-4 pb-3 gp-section-edge">
        <h2 id="restore-turn-modal-title" class="text-sm font-semibold text-textPrimary">
          Restore turn checkpoint
        </h2>
        <p class="text-micro text-textMuted mt-1 leading-relaxed">
          Reset working tree to checkpoint
          <span class="font-mono text-accent bg-surface px-1.5 py-0.5 rounded border border-border">
            {shortHash(restoreTarget.commit)}
          </span>
          ({formatRelativeTurnTime(restoreTarget.created_at)}{#if restoreTarget.branch} · <span class="font-mono text-textPrimary">{restoreTarget.branch}</span>{/if})
        </p>
      </div>

      <div class="p-4 space-y-3">
        {#if restoreOmissionCount > 0 || restoreTarget.omissions.wholesale}
          <div class="rounded-lg border border-warn/35 bg-warn/10 px-3 py-2 text-micro space-y-1">
            <div class="flex items-center gap-1.5 font-medium text-textPrimary">
              <ShieldAlert size={13} class="text-warn shrink-0" />
              <span>
                {restoreOmissionCount > 0
                  ? `${restoreOmissionCount} omitted ${restoreOmissionCount === 1 ? "file" : "files"} in checkpoint`
                  : "Checkpoint had omitted untracked files"}
              </span>
            </div>
            {#each formatOmissionSummary(restoreTarget.omissions) as note (note)}
              <div class="text-textMuted">{note}</div>
            {/each}
          </div>
        {/if}

        {#if dirtyWorktreeWarning}
          <div
            class="rounded-lg border border-warn/35 bg-warn/15 p-3 flex items-start gap-2"
            role="alert"
            data-testid="turn-restore-dirty-warning"
          >
            <AlertTriangle size={14} class="text-warn shrink-0 mt-0.5" />
            <p class="text-micro text-textPrimary leading-relaxed">{dirtyWorktreeWarning}</p>
          </div>

          <Checkbox
            label="Force overwrite dirty worktree"
            checked={forceOverwrite}
            disabled={restoring}
            testId="turn-restore-force-checkbox"
            onchange={(next) => (forceOverwrite = next)}
          />
        {:else}
          <p class="text-micro text-textMuted leading-relaxed">
            GitPulse will create a pre-restore snapshot under <code>refs/gitpulse/ops/</code> before resetting the working tree.
          </p>
        {/if}

        {#if restoreError}
          <div class="gp-notice" data-tone="danger" role="alert">
            {restoreError}
          </div>
        {/if}
      </div>

      <div class="px-4 py-3 bg-surface/60 flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          disabled={restoring}
          onclick={closeRestoreModal}
        >
          Cancel
        </button>
        <button
          type="button"
          class={dirtyWorktreeWarning && forceOverwrite
            ? "gp-btn border-warn/65! bg-warn! text-black! font-medium"
            : "gp-btn-primary"}
          disabled={restoring || needsForceConfirmation}
          data-testid="turn-restore-confirm-btn"
          onclick={() => void confirmRestore()}
        >
          {#if restoring}
            Restoring…
          {:else if dirtyWorktreeWarning && forceOverwrite}
            Force restore checkpoint
          {:else}
            Restore checkpoint
          {/if}
        </button>
      </div>
    </div>
  </div>
{/if}
