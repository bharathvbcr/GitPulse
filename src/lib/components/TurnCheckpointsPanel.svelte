<script lang="ts">
  import {
    AlertTriangle,
    ArrowLeft,
    CheckCircle2,
    Filter,
    GitBranch,
    History,
    RefreshCw,
    RotateCcw,
    Shield,
    ShieldAlert,
    ShieldCheck,
    Undo2,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import {
    diffTurnCheckpoint,
    filterTurnCheckpoints,
    formatOmissionSummary,
    formatRelativeTurnTime,
    formatRuntimeBadge,
    getTurnCheckpointSettings,
    inferTurnRuntime,
    isDirtyWorktreeError,
    listCommandSafetyVerdicts,
    listRecentRestoreSnapshots,
    listTurnCheckpoints,
    restoreTurnCheckpoint,
    saveTurnCheckpointSettings,
    totalOmittedFiles,
    undoTurnCheckpointRestore,
    verdictsForTurn,
    type CommandSafetyVerdictEntry,
    type RecentRestoreSnapshot,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointSettingsView,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
    onClose?: () => void;
  }

  let { repoPath, onClose }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let verdicts = $state<CommandSafetyVerdictEntry[]>([]);
  let settings = $state<TurnCheckpointSettingsView | null>(null);
  let settingsSaving = $state(false);
  let recentRestores = $state<RecentRestoreSnapshot[]>([]);

  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(true);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let restoring = $state(false);
  let dirtyConfirmRef = $state<string | null>(null);
  let undoing = $state(false);
  let actionBanner = $state<{ tone: "ok" | "danger"; message: string; opRef?: string } | null>(null);

  let listGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  const filtered = $derived(filterTurnCheckpoints(listData?.entries ?? [], query));
  const latestRestore = $derived<RecentRestoreSnapshot | null>(recentRestores[0] ?? null);

  const repoName = $derived.by(() => {
    if (!repoPath) return "";
    const parts = repoPath.replace(/\\/g, "/").split("/").filter(Boolean);
    return parts[parts.length - 1] ?? repoPath;
  });

  function previousEntryFor(turnId: string): TurnCheckpointSummary | null {
    if (!listData) return null;
    const idx = listData.entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= listData.entries.length) return null;
    return listData.entries[idx + 1];
  }

  function previousIdFor(turnId: string): string | null {
    return previousEntryFor(turnId)?.id ?? null;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  function turnVerdictsFor(entry: TurnCheckpointSummary): CommandSafetyVerdictEntry[] {
    const prev = previousEntryFor(entry.id);
    return verdictsForTurn(entry, verdicts, prev?.created_at ?? null);
  }

  const selectedVerdicts = $derived(selected ? turnVerdictsFor(selected) : []);
  const selectedRuntime = $derived(selected ? inferTurnRuntime(selected, selectedVerdicts) : "Agent");

  async function refresh() {
    if (!repoPath) {
      listData = null;
      verdicts = [];
      settings = null;
      recentRestores = [];
      return;
    }
    listGuard?.cancel();
    const guard = createAsyncGuard();
    listGuard = guard;
    loading = true;
    loadError = null;
    try {
      const [nextList, nextSettings, nextVerdicts, nextRestores] = await Promise.all([
        listTurnCheckpoints(repoPath, 60),
        getTurnCheckpointSettings(repoPath).catch(() => null),
        listCommandSafetyVerdicts(repoPath, 200).catch(() => [] as CommandSafetyVerdictEntry[]),
        listRecentRestoreSnapshots(repoPath, 10).catch(() => [] as RecentRestoreSnapshot[]),
      ]);
      if (!guard.isLive()) return;
      listData = nextList;
      if (nextSettings) settings = nextSettings;
      verdicts = nextVerdicts;
      recentRestores = nextRestores;

      if (selected) {
        const stillThere = nextList.entries.find((e) => e.id === selected?.id) ?? null;
        if (stillThere) {
          selected = stillThere;
        } else {
          selected = nextList.entries[0] ?? null;
          if (selected) {
            void loadDiffForEntry(selected, previousIdFor(selected.id) !== null);
          } else {
            diffData = null;
          }
        }
      } else if (nextList.entries.length > 0) {
        const first = nextList.entries[0];
        selected = first;
        const hasPrev = nextList.entries.length > 1;
        againstPrevious = hasPrev;
        void loadDiffForEntry(first, hasPrev);
      }
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function loadDiffForEntry(entry: TurnCheckpointSummary, comparePrev: boolean) {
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
      if (guard.isLive()) diffData = next;
    } catch (err) {
      if (guard.isLive()) diffError = describeError(err, "diff");
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTurn(entry: TurnCheckpointSummary) {
    selected = entry;
    dirtyConfirmRef = null;
    const hasPrev = previousIdFor(entry.id) !== null;
    againstPrevious = hasPrev;
    diffData = null;
    diffError = null;
    if (!hasPrev && entry.parent === null) {
      diffLoading = false;
      return;
    }
    void loadDiffForEntry(entry, hasPrev);
  }

  function setCompareMode(comparePrev: boolean) {
    againstPrevious = comparePrev;
    if (selected) void loadDiffForEntry(selected, comparePrev);
  }

  async function toggleRepoCheckpoints() {
    if (!repoPath || settingsSaving) return;
    const nextEnabled = !(settings?.effective_enabled ?? false);
    settingsSaving = true;
    try {
      settings = await saveTurnCheckpointSettings(repoPath, nextEnabled);
      actionBanner = {
        tone: "ok",
        message: nextEnabled
          ? "Turn checkpoints enabled for this repository."
          : "Turn checkpoints paused for this repository.",
      };
    } catch (err) {
      actionBanner = {
        tone: "danger",
        message: describeError(err, "settings"),
      };
    } finally {
      settingsSaving = false;
    }
  }

  async function resetRepoOverride() {
    if (!repoPath || settingsSaving) return;
    settingsSaving = true;
    try {
      settings = await saveTurnCheckpointSettings(repoPath, null);
      actionBanner = {
        tone: "ok",
        message: `Repository now inherits global default (${settings.global_enabled ? "On" : "Off"}).`,
      };
    } catch (err) {
      actionBanner = {
        tone: "danger",
        message: describeError(err, "settings"),
      };
    } finally {
      settingsSaving = false;
    }
  }

  async function handleRestore(force = false) {
    if (!repoPath || !selected || restoring) return;
    restoring = true;
    actionBanner = null;
    try {
      const res = await restoreTurnCheckpoint(repoPath, selected.ref_name, { force });
      dirtyConfirmRef = null;
      const snapshot: RecentRestoreSnapshot = {
        seq: res.op_snapshot_seq,
        op_ref: res.op_snapshot_ref,
        label: `restore ${selected.label || selected.id}`,
        created_at: Math.floor(Date.now() / 1000),
        has_stash: res.forced,
      };
      recentRestores = [
        snapshot,
        ...recentRestores.filter((r) => r.op_ref !== snapshot.op_ref),
      ];
      actionBanner = {
        tone: "ok",
        message: `Restored checkpoint ${shortHash(res.commit)}. Pre-restore worktree saved to op/${res.op_snapshot_seq}.`,
        opRef: res.op_snapshot_ref,
      };
      void refresh();
    } catch (err) {
      const msg = describeError(err, "restore");
      if (!force && isDirtyWorktreeError(msg)) {
        dirtyConfirmRef = selected.ref_name;
      } else {
        dirtyConfirmRef = null;
        actionBanner = { tone: "danger", message: msg };
      }
    } finally {
      restoring = false;
    }
  }

  async function handleUndoRestore(opRef?: string) {
    const targetRef = opRef ?? latestRestore?.op_ref;
    if (!repoPath || !targetRef || undoing) return;
    undoing = true;
    actionBanner = null;
    try {
      const res = await undoTurnCheckpointRestore(repoPath, targetRef);
      actionBanner = {
        tone: "ok",
        message: res.restored_from_stash
          ? `Undid restore via ${targetRef.replace("refs/gitpulse/", "")} (dirty worktree restored).`
          : `Undid restore via ${targetRef.replace("refs/gitpulse/", "")}.`,
      };
      void refresh();
    } catch (err) {
      actionBanner = {
        tone: "danger",
        message: describeError(err, "restore"),
      };
    } finally {
      undoing = false;
    }
  }

  $effect(() => {
    void repoPath;
    selected = null;
    diffData = null;
    diffError = null;
    dirtyConfirmRef = null;
    actionBanner = null;
    listData = null;
    void refresh();
    return () => {
      listGuard?.cancel();
      diffGuard?.cancel();
    };
  });
</script>

<div class="flex flex-1 flex-col min-h-0 overflow-hidden bg-background text-meta">
  <!-- Top workspace toolbar -->
  <header class="shrink-0 flex flex-wrap items-center justify-between gap-2 border-b border-border bg-surface/75 px-3 py-2">
    <div class="flex items-center gap-2 min-w-0">
      {#if onClose}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          data-variant="ghost"
          onclick={onClose}
          title="Return to Files diff"
        >
          <ArrowLeft size={12} />
          <span>Files</span>
        </button>
      {/if}
      <div class="flex items-center gap-1.5 min-w-0">
        <Shield size={14} class="shrink-0 text-accent" />
        <h2 class="text-sm font-semibold text-text truncate">Turn Checkpoints &amp; Safety Audit</h2>
      </div>
      {#if repoPath}
        <span class="gp-chip hidden sm:inline-flex items-center gap-1 font-mono text-micro" data-tone="neutral">
          <GitBranch size={10} />
          <span class="truncate max-w-[180px]">{repoName}{selected?.branch ? ` · ${selected.branch}` : ""}</span>
        </span>
      {/if}
    </div>

    {#if repoPath}
      <div class="flex flex-wrap items-center gap-2">
        <!-- Per-repository checkpoints toggle -->
        <div class="flex items-center gap-1.5 rounded-md border border-border bg-background/80 px-2 py-1 text-micro">
          <span class="text-textMuted">Repo checkpoints:</span>
          <button
            type="button"
            role="switch"
            aria-checked={settings?.effective_enabled ?? false}
            aria-label="Toggle turn checkpoints for this repository"
            disabled={settingsSaving}
            onclick={() => void toggleRepoCheckpoints()}
            class="inline-flex items-center gap-1.5 rounded-full px-1.5 py-0.5 font-medium transition-colors cursor-pointer {settings?.effective_enabled
              ? 'bg-ok/15 text-ok border border-ok/35'
              : 'bg-surface text-textMuted border border-border'}"
          >
            <span
              class="h-2 w-2 rounded-full {settings?.effective_enabled ? 'bg-ok' : 'bg-textMuted/50'}"
            ></span>
            <span>{settings?.effective_enabled ? "On" : "Off"}</span>
          </button>
          {#if settings && settings.repo_override !== null}
            <span class="text-textMuted/80 hidden md:inline">Override</span>
            <button
              type="button"
              class="text-accent hover:underline cursor-pointer"
              disabled={settingsSaving}
              onclick={() => void resetRepoOverride()}
              title="Reset to global default ({settings.global_enabled ? 'On' : 'Off'})"
            >
              Reset
            </button>
          {:else if settings}
            <span class="text-textMuted/75 hidden md:inline">Default</span>
          {/if}
        </div>

        <!-- Undo last restore button -->
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={!latestRestore || undoing}
          onclick={() => void handleUndoRestore()}
          title={latestRestore
            ? `Revert last restore using ${latestRestore.op_ref}`
            : "No checkpoint restore snapshot available yet"}
        >
          <Undo2 size={12} />
          <span>{undoing ? "Undoing…" : "Undo last restore"}</span>
          {#if latestRestore}
            <span class="rounded bg-surface px-1 py-0.5 font-mono text-[10px] text-textMuted border border-border/70">
              op/{latestRestore.seq}
            </span>
          {/if}
        </button>
      </div>
    {/if}
  </header>

  {#if !repoPath}
    <div class="flex flex-1 items-center justify-center p-6 text-textMuted text-micro">
      Open a repository to inspect agent turn checkpoints and command safety verdicts.
    </div>
  {:else}
    <!-- Split-pane workspace -->
    <div class="flex flex-1 min-h-0 overflow-hidden">
      <!-- Left timeline rail -->
      <aside class="w-[290px] lg:w-[320px] shrink-0 border-r border-border bg-surface/40 flex flex-col min-h-0">
        <div class="shrink-0 flex items-center gap-1.5 border-b border-border/70 px-2.5 py-2">
          <Filter size={12} class="shrink-0 text-textMuted" />
          <input
            bind:value={query}
            type="text"
            placeholder="Filter turns, branches, sessions…"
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
            <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
          </button>
        </div>

        <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-1.5">
          {#if loading && !listData}
            <div class="p-3 text-micro text-textMuted">Loading turn checkpoints…</div>
          {:else if loadError}
            <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
              <div>{loadError}</div>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>
                Try again
              </button>
            </div>
          {:else if filtered.length === 0}
            <div class="flex flex-col items-center justify-center gap-1.5 p-6 text-center text-micro text-textMuted">
              <History size={18} />
              <span class="font-medium text-text">
                {listData?.entries.length ? "No turns match filter." : "No turn checkpoints recorded yet."}
              </span>
              <span class="opacity-80">
                Snapshots appear under <code>refs/gitpulse/turns/</code> after agent turns.
              </span>
            </div>
          {:else}
            {#each filtered as entry (entry.id)}
              {@const entryVerdicts = turnVerdictsFor(entry)}
              {@const blockedCount = entryVerdicts.filter((v) => v.decision === "deny").length}
              {@const omitted = totalOmittedFiles(entry.omissions)}
              {@const runtime = inferTurnRuntime(entry, entryVerdicts)}
              {@const isSelected = selected?.id === entry.id}
              <button
                type="button"
                class="w-full rounded-md border px-2.5 py-2 text-left transition-colors space-y-1.5 cursor-pointer {isSelected
                  ? 'border-accent/80 bg-accent/10 shadow-xs'
                  : 'border-border/70 bg-background/70 hover:border-accent/45 hover:bg-surface/80'}"
                aria-current={isSelected ? "true" : undefined}
                onclick={() => selectTurn(entry)}
              >
                <div class="flex items-start gap-2">
                  <span class="mt-0.5 shrink-0" title={blockedCount > 0 ? `${blockedCount} blocked command(s)` : "Policy verified"}>
                    {#if blockedCount > 0}
                      <ShieldAlert size={13} class="text-danger" />
                    {:else if omitted > 0}
                      <ShieldAlert size={13} class="text-warn" />
                    {:else}
                      <ShieldCheck size={13} class="text-ok" />
                    {/if}
                  </span>
                  <span class="flex-1 min-w-0 text-xs font-medium text-text line-clamp-2 leading-snug">
                    {entry.label || entry.id}
                  </span>
                  <span class="shrink-0 font-mono text-[10px] text-textMuted">
                    {formatRelativeTurnTime(entry.created_at)}
                  </span>
                </div>

                <div class="flex items-center justify-between gap-1.5 pl-5 text-[11px] font-mono text-textMuted">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <span class="rounded bg-surface px-1.5 py-0.5 text-[10px] text-text border border-border/70">
                      {runtime}
                    </span>
                    {#if blockedCount > 0}
                      <span class="rounded bg-danger/15 px-1.5 py-0.5 text-[10px] text-danger border border-danger/30">
                        {blockedCount} blocked
                      </span>
                    {/if}
                  </div>
                  <span
                    class="shrink-0 flex items-center gap-1 tabular-nums"
                    title={entry.stats_complete ? undefined : "Stats truncated at capture limit"}
                  >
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
      </aside>

      <!-- Right detail pane -->
      <section class="flex-1 min-w-0 flex flex-col min-h-0 overflow-hidden bg-background">
        {#if !selected}
          <div class="flex flex-1 flex-col items-center justify-center gap-2 p-8 text-center text-micro text-textMuted">
            <ShieldCheck size={22} class="text-textMuted/60" />
            <div class="text-xs font-medium text-text">Select a turn checkpoint</div>
            <div class="max-w-sm opacity-80">
              Inspect the unified diff, review command safety verdicts logged by the policy broker, or safely restore the worktree.
            </div>
          </div>
        {:else}
          <!-- Detail header -->
          <div class="shrink-0 border-b border-border bg-surface/50 px-4 py-3 space-y-2.5">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="min-w-0 space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <h3 class="text-sm font-semibold text-text break-words">
                    {selected.label || selected.id}
                  </h3>
                  <span class="gp-chip text-[10px] font-mono" data-tone="neutral">{selectedRuntime}</span>
                </div>
                <div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-micro font-mono text-textMuted">
                  <span title={selected.ref_name} class="truncate max-w-[300px]">{selected.ref_name}</span>
                  <span>·</span>
                  <span>
                    {#if diffData}
                      {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
                    {:else}
                      {shortHash(selected.commit)}
                    {/if}
                  </span>
                  {#if selected.session_id}
                    <span>·</span>
                    <span title="Session {selected.session_id}">session {selected.session_id.slice(0, 8)}</span>
                  {/if}
                  <span>·</span>
                  <span>
                    {selected.files} {selected.files === 1 ? "file" : "files"}
                    (<span class="text-ok">+{selected.additions}</span>
                    <span class="text-danger">−{selected.deletions}</span>)
                  </span>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-2 shrink-0">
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
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={restoring}
                  onclick={() => void handleRestore(false)}
                >
                  <RotateCcw size={12} />
                  <span>{restoring ? "Restoring…" : "Restore checkpoint"}</span>
                </button>
              </div>
            </div>

            {#if dirtyConfirmRef === selected.ref_name}
              <div
                class="flex flex-wrap items-center justify-between gap-2 rounded-md border border-warn/45 bg-warn/10 px-3 py-2 text-micro"
                role="alert"
              >
                <div class="flex items-center gap-2 text-text">
                  <AlertTriangle size={14} class="shrink-0 text-warn" />
                  <span>
                    Working tree has uncommitted changes. Overwrite now? Your current worktree will be pinned to a pre-restore op snapshot first.
                  </span>
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={restoring}
                    onclick={() => (dirtyConfirmRef = null)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="danger"
                    data-size="sm"
                    disabled={restoring}
                    onclick={() => void handleRestore(true)}
                  >
                    Overwrite &amp; restore
                  </button>
                </div>
              </div>
            {/if}

            {#if actionBanner}
              <div
                class="flex flex-wrap items-center justify-between gap-2 rounded-md border px-3 py-1.5 text-micro {actionBanner.tone === 'ok'
                  ? 'border-ok/35 bg-ok/10 text-text'
                  : 'border-danger/40 bg-danger/10 text-text'}"
                role={actionBanner.tone === "danger" ? "alert" : "status"}
              >
                <div class="flex items-center gap-1.5">
                  {#if actionBanner.tone === "ok"}
                    <CheckCircle2 size={13} class="shrink-0 text-ok" />
                  {:else}
                    <AlertTriangle size={13} class="shrink-0 text-danger" />
                  {/if}
                  <span>{actionBanner.message}</span>
                </div>
                {#if actionBanner.opRef}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={undoing}
                    onclick={() => void handleUndoRestore(actionBanner?.opRef)}
                  >
                    <Undo2 size={11} />
                    <span>Undo</span>
                  </button>
                {/if}
              </div>
            {/if}
          </div>

          <!-- Detail scrollable body -->
          <div class="flex-1 min-h-0 overflow-y-auto p-4 space-y-4">
            <!-- Command safety verdicts section -->
            <div class="rounded-md border border-border bg-surface/40 overflow-hidden">
              <div class="flex items-center justify-between gap-2 border-b border-border/70 px-3 py-2">
                <div class="flex items-center gap-1.5 text-xs font-semibold text-text">
                  <Shield size={13} class="text-accent" />
                  <span>Command safety verdicts ({selectedVerdicts.length})</span>
                </div>
                <span class="text-[11px] font-mono text-textMuted">Logged to durable ledger</span>
              </div>

              {#if selectedVerdicts.length === 0}
                <div class="px-3 py-2.5 text-micro text-textMuted flex items-center gap-2">
                  <ShieldCheck size={13} class="text-ok shrink-0" />
                  <span>No blocked or audited shell commands recorded for this turn.</span>
                </div>
              {:else}
                <div class="divide-y divide-border/60">
                  {#each selectedVerdicts as verdict (verdict.id)}
                    <div class="flex items-start justify-between gap-3 px-3 py-2 text-micro">
                      <div class="flex items-start gap-2 min-w-0">
                        {#if verdict.decision === "deny"}
                          <span class="mt-0.5 shrink-0 rounded bg-danger/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-danger border border-danger/35">
                            BLOCKED
                          </span>
                        {:else if verdict.decision === "ask"}
                          <span class="mt-0.5 shrink-0 rounded bg-warn/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-warn border border-warn/35">
                            ASK
                          </span>
                        {:else}
                          <span class="mt-0.5 shrink-0 rounded bg-ok/15 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-ok border border-ok/35">
                            ALLOWED
                          </span>
                        {/if}
                        <div class="min-w-0 space-y-0.5">
                          <div class="font-mono text-text break-all">{verdict.command}</div>
                          {#if verdict.reason || verdict.rule}
                            <div class="text-[11px] text-textMuted">
                              {#if verdict.rule && verdict.reason}
                                <span class="font-mono text-text/80">{verdict.rule}</span>{" — "}{verdict.reason}
                              {:else if verdict.rule}
                                <span class="font-mono text-text/80">{verdict.rule}</span>
                              {:else}
                                {verdict.reason}
                              {/if}
                            </div>
                          {/if}
                        </div>
                      </div>
                      <div class="shrink-0 flex items-center gap-1.5 font-mono text-[10px] text-textMuted">
                        <span class="rounded bg-background px-1.5 py-0.5 border border-border/70">
                          {formatRuntimeBadge(verdict.runtime)}
                        </span>
                        {#if verdict.target === "ssh"}
                          <span class="rounded bg-accent/15 px-1.5 py-0.5 text-accent border border-accent/30">
                            SSH
                          </span>
                        {/if}
                      </div>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>

            <!-- Omissions guardrail notice -->
            {#if totalOmittedFiles(selected.omissions) > 0 || selected.omissions.wholesale}
              <div class="rounded-md border border-warn/35 bg-warn/10 px-3 py-2 text-micro space-y-0.5">
                <div class="flex items-center gap-1.5 font-medium text-text">
                  <ShieldAlert size={13} class="text-warn shrink-0" />
                  <span>Checkpoint omissions</span>
                </div>
                {#each formatOmissionSummary(selected.omissions) as note (note)}
                  <div class="text-textMuted">{note}</div>
                {/each}
              </div>
            {/if}

            <!-- Unified diff -->
            {#if !previousTurnId && selected.parent === null}
              <div class="rounded-md border border-border px-3 py-2.5 text-micro text-textMuted">
                Initial checkpoint has no parent commit or earlier turn to diff against.
              </div>
            {:else if diffLoading}
              <div class="py-4 text-micro text-textMuted">Loading turn diff…</div>
            {:else if diffError}
              <div class="gp-notice space-y-1.5" data-tone="danger" role="alert">
                <div>{diffError}</div>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => selected && void loadDiffForEntry(selected, againstPrevious)}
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
          </div>
        {/if}
      </section>
    </div>
  {/if}
</div>
