<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import type { ReflogPage } from "../branches/types";
  import type { OpSnapshotList } from "../ops/model";

  // Survives the per-tab remount so revisiting the reflog view renders the
  // last-known table instantly; the fetch then refreshes it in place.
  const reflogCache = createRepoPanelCache<ReflogPage>();
  const opCache = createRepoPanelCache<OpSnapshotList>();
</script>

<script lang="ts">
  import type { ReflogEntry, ReflogPage } from "../branches/types";
  import type {
    OpRefEntry,
    OpSnapshotList,
    OpSnapshotSummary,
    OpUndoOutcome,
    OpUndoPlan,
  } from "../ops/model";
  import type { Guarded } from "../stores/harnessStore";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore } from "../stores/graphStore";
  import { filterStore } from "../stores/filterStore";
  import { invoke } from "../ipc/invoke";
  import { AlertCircle, History, RotateCcw } from "@lucide/svelte";
  import EmptyState from "./EmptyState.svelte";
  import Checkbox from "./Checkbox.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import Skeleton from "./Skeleton.svelte";
  import VirtualHistoryList from "./VirtualHistoryList.svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { formatDate, plural, shortHash } from "../format";
  import { reportPanelError } from "../diagnostics/report";
  import { suspectsQuery, suspectMarks } from "../codeintel/suspectsQuery";

  type ReflogMode = "reflog" | "ops";
  const MODE_OPTIONS: readonly { value: ReflogMode; label: string; title: string }[] = [
    { value: "reflog", label: "HEAD moves", title: "Git reflog entries for HEAD" },
    { value: "ops", label: "Agent ops", title: "Pre-write snapshots recorded under refs/gitpulse/ops" },
  ];

  const REFLOG_PAGE_SIZE = 100;
  const OP_PAGE_SIZE = 50;
  const SEARCH_DEBOUNCE_MS = 180;

  let mode: ReflogMode = $state("reflog");
  let entries: ReflogEntry[] = $state([]);
  let total = $state(0);
  let filteredTotal = $state(0);
  let nextCursor = $state<string | null>(null);
  let hasMore = $state(false);
  let loading = $state(false);
  let loadingMore = $state(false);
  let errorMsg = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;
  let loadMoreInflight: AsyncGuard | null = null;
  /** The entry last selected here; several entries can name one commit. */
  let selectedSelector = $state<string | null>(null);

  let opEntries: OpSnapshotSummary[] = $state([]);
  let opTotal = $state(0);
  let opFilteredTotal = $state(0);
  let opNextCursor = $state<string | null>(null);
  let opHasMore = $state(false);
  let opLoading = $state(false);
  let opLoadingMore = $state(false);
  let opErrorMsg = $state<string | null>(null);
  let opInflight: AsyncGuard | null = null;
  let opLoadMoreInflight: AsyncGuard | null = null;
  let reviewingOp: OpSnapshotSummary | null = $state(null);
  let confirmDirty = $state(false);
  let undoing = $state(false);
  let undoError = $state<string | null>(null);
  let undoSuccess = $state<string | null>(null);

  let activeQuery = $state($filterStore.searchQuery.trim());
  let selectedCommitId = $derived($graphStore.selectedCommit?.id ?? null);
  // Commits the Suspects list ranked, marked here too: a HEAD move that is
  // also a suspect is the recovery point worth reading first.
  let marks = $derived(suspectMarks($suspectsQuery, $currentRepoPath));

  function diffRefStatus(entry: OpRefEntry): "unchanged" | "deleted" | "moved" {
    if (entry.current_oid === entry.oid) return "unchanged";
    if (entry.current_oid === null) return "deleted";
    return "moved";
  }

  function changedRefCount(snap: OpSnapshotSummary): number {
    return snap.refs.filter((r) => r.current_oid !== r.oid).length;
  }

  function applyReflogPage(page: ReflogPage) {
    entries = page.entries;
    total = page.total;
    filteredTotal = page.filtered_total;
    nextCursor = page.next_cursor;
    hasMore = page.has_more;
  }

  function applyOpPage(list: OpSnapshotList) {
    opEntries = list.entries;
    opTotal = list.total;
    opFilteredTotal = list.filtered_total;
    opNextCursor = list.next_cursor;
    opHasMore = list.has_more;
  }

  async function loadOps(queryOverride?: string) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const query = (queryOverride ?? activeQuery).trim();
    opInflight?.cancel();
    opLoadMoreInflight?.cancel();
    const guard = createAsyncGuard();
    opInflight = guard;
    opLoading = true;
    opLoadingMore = false;
    opErrorMsg = null;
    try {
      const payload: Record<string, unknown> = {
        repoPath: repo,
        limit: OP_PAGE_SIZE,
      };
      if (query) payload.query = query;
      const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", payload);
      if (!guard.isLive()) return;
      applyOpPage(list);
      if (!query) opCache.set(repo, list);
      if (reviewingOp) {
        const refreshed = list.entries.find((item) => item.seq === reviewingOp?.seq) ?? null;
        reviewingOp = refreshed;
      }
    } catch (err) {
      if (!guard.isLive()) return;
      const reported = reportPanelError("reflog", err);
      opErrorMsg = `${describeFailure({ verb: "load", object: "agent operations" }, err).headline} ${reported}`;
      opEntries = [];
      opTotal = 0;
      opFilteredTotal = 0;
      opNextCursor = null;
      opHasMore = false;
    } finally {
      if (guard.isLive()) opLoading = false;
    }
  }

  async function loadMoreOps() {
    const repo = $repoStore.currentPath;
    const cursor = opNextCursor;
    if (!repo || !cursor || opLoading || opLoadingMore) return;
    const query = activeQuery.trim();
    opLoadMoreInflight?.cancel();
    const guard = createAsyncGuard();
    opLoadMoreInflight = guard;
    opLoadingMore = true;
    try {
      const parsedSeq = Number(cursor);
      const payload: Record<string, unknown> = {
        repoPath: repo,
        limit: OP_PAGE_SIZE,
        cursor,
      };
      if (Number.isSafeInteger(parsedSeq) && parsedSeq >= 0) {
        payload.beforeSeq = parsedSeq;
      }
      if (query) payload.query = query;
      const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", payload);
      if (!guard.isLive()) return;
      const seen = new Set(opEntries.map((item) => item.seq));
      const appended = list.entries.filter((item) => !seen.has(item.seq));
      opEntries = [...opEntries, ...appended];
      opTotal = list.total;
      if (!query) {
        opFilteredTotal = list.total;
      } else {
        opFilteredTotal = Math.max(opFilteredTotal, opEntries.length);
      }
      opNextCursor = list.next_cursor;
      opHasMore = list.has_more;
    } catch (err) {
      if (!guard.isLive()) return;
      const reported = reportPanelError("reflog", err);
      opErrorMsg = `${describeFailure({ verb: "load", object: "more agent operations" }, err).headline} ${reported}`;
    } finally {
      if (guard.isLive()) opLoadingMore = false;
    }
  }

  function selectMode(next: ReflogMode) {
    if (mode === next) return;
    mode = next;
    const repo = $repoStore.currentPath;
    if (!repo) return;
    if (next === "ops") {
      if (!activeQuery) {
        const cached = opCache.get(repo);
        if (cached) applyOpPage(cached);
      }
      void loadOps();
    } else {
      if (!activeQuery) {
        const cached = reflogCache.get(repo);
        if (cached) applyReflogPage(cached);
      }
      void load();
    }
  }

  function beginReviewUndo(snap: OpSnapshotSummary) {
    if (reviewingOp?.seq === snap.seq) {
      reviewingOp = null;
      confirmDirty = false;
      undoError = null;
      return;
    }
    reviewingOp = snap;
    confirmDirty = false;
    undoError = null;
    undoSuccess = null;
  }

  function cancelReviewUndo() {
    reviewingOp = null;
    confirmDirty = false;
    undoError = null;
  }

  async function confirmUndo() {
    const repo = $repoStore.currentPath;
    const snap = reviewingOp;
    if (!repo || !snap || undoing) return;
    undoing = true;
    undoError = null;
    undoSuccess = null;
    const plan: OpUndoPlan = {
      seq: snap.seq,
      expected_refs: snap.refs.map((r) => ({
        refname: r.refname,
        expected_oid: r.current_oid,
      })),
      confirm_dirty: confirmDirty,
    };
    try {
      const result = await invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
        repoPath: repo,
        plan,
      });
      if ($repoStore.currentPath !== repo) return;
      const outcome = result.output;
      undoSuccess = `Restored ${plural(outcome.restored_refs, "reference", "references")} from snapshot #${outcome.seq}.`;
      reviewingOp = null;
      confirmDirty = false;
      await Promise.all([loadOps(), load(), repoStore.refresh(repo)]);
    } catch (err) {
      if ($repoStore.currentPath !== repo) return;
      const reported = reportPanelError("reflog", err);
      undoError = `${describeFailure({ verb: "restore", object: "this snapshot" }, err).headline} ${reported}`;
    } finally {
      undoing = false;
    }
  }

  async function load(queryOverride?: string) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const query = (queryOverride ?? activeQuery).trim();
    inflight?.cancel();
    loadMoreInflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    loadingMore = false;
    errorMsg = null;
    try {
      const payload: Record<string, unknown> = {
        repoPath: repo,
        limit: REFLOG_PAGE_SIZE,
      };
      if (query) payload.query = query;
      const page = await invoke<ReflogPage>("cmd_get_reflog_cursor", payload);
      if (!guard.isLive()) return;
      applyReflogPage(page);
      if (!query) reflogCache.set(repo, page);
    } catch (err) {
      if (!guard.isLive()) return;
      const reported = reportPanelError("reflog", err);
      errorMsg = `${describeFailure({ verb: "load", object: "the reflog" }, err).headline} ${reported}`;
      entries = [];
      total = 0;
      filteredTotal = 0;
      nextCursor = null;
      hasMore = false;
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function loadMore() {
    const repo = $repoStore.currentPath;
    const cursor = nextCursor;
    if (!repo || !cursor || loading || loadingMore) return;
    const query = activeQuery.trim();
    loadMoreInflight?.cancel();
    const guard = createAsyncGuard();
    loadMoreInflight = guard;
    loadingMore = true;
    try {
      const payload: Record<string, unknown> = {
        repoPath: repo,
        cursor,
        limit: REFLOG_PAGE_SIZE,
      };
      if (query) payload.query = query;
      const page = await invoke<ReflogPage>("cmd_get_reflog_cursor", payload);
      if (!guard.isLive()) return;
      const seen = new Set(entries.map((item) => item.selector));
      const appended = page.entries.filter((item) => !seen.has(item.selector));
      entries = [...entries, ...appended];
      total = page.total;
      filteredTotal = page.filtered_total;
      nextCursor = page.next_cursor;
      hasMore = page.has_more;
    } catch (err) {
      if (!guard.isLive()) return;
      const reported = reportPanelError("reflog", err);
      errorMsg = `${describeFailure({ verb: "load", object: "more reflog entries" }, err).headline} ${reported}`;
    } finally {
      if (guard.isLive()) loadingMore = false;
    }
  }

  /**
   * Shows the entry's commit in the details pane below this list, in place,
   * through the path every Graph list selects by (`selectHistoryCommit`).
   *
   * It used to hand off to `inspectCommitInHistory`, which selected the
   * commit on Graph while this pane, then its own section, stayed on screen:
   * the click changed nothing anyone could see. Selection by id also reaches
   * commits the graph walk does not draw, which is what a reflog is for; the
   * pin keeps it selected when a filter typed above stops the graph drawing it.
   */
  function inspectEntry(entry: ReflogEntry) {
    selectedSelector = entry.selector;
    repoStore.selectHistoryCommit(entry.commit_id, {
      summary: `${entry.action}: ${entry.message}`,
      pin: true,
      // The details pane's branch-here and reset-here name it by this.
      label: entry.selector,
    });
  }

  /**
   * HEAD moved (a reset or checkout from the details pane, a commit made in
   * the terminal): the reflog gained an entry. Keyed on the graph's head for
   * the same repository only — a repository switch is the effect below's.
   */
  let seenHead: { repo: string | null; head: string | null } | null = null;
  $effect(() => {
    const repo = $currentRepoPath;
    const head = $graphStore.headId;
    untrack(() => {
      const prev = seenHead;
      seenHead = { repo, head };
      // A null head is the graph not having loaded yet (a cold mount, a
      // repository it had not cached): its arrival is not a move, and the
      // repository effect below already loads for it.
      if (prev && prev.repo === repo && prev.head && head && prev.head !== head) void load();
      if (prev && prev.repo === repo && prev.head && head && prev.head !== head && mode === "ops") void loadOps();
    });
  });

  // Debounce backend query execution when the shared history search input changes.
  $effect(() => {
    const nextQuery = $filterStore.searchQuery.trim();
    return untrack(() => {
      if (nextQuery === activeQuery) return;
      const timer = setTimeout(() => {
        activeQuery = nextQuery;
        if (mode === "ops") {
          void loadOps(nextQuery);
        } else {
          void load(nextQuery);
        }
      }, SEARCH_DEBOUNCE_MS);
      return () => clearTimeout(timer);
    });
  });

  $effect(() => {
    return () => {
      inflight?.cancel();
      loadMoreInflight?.cancel();
      opInflight?.cancel();
      opLoadMoreInflight?.cancel();
    };
  });

  // Keyed on the repository alone: the ~6s status poll and stats drains
  // re-emit the store object, and a rerun per emission would cancel and
  // restart the reflog IPC each time.
  $effect(() => {
    const repo = $currentRepoPath;
    return untrack(() => {
      if (!repo) {
        inflight?.cancel();
        loadMoreInflight?.cancel();
        opInflight?.cancel();
        opLoadMoreInflight?.cancel();
        entries = [];
        total = 0;
        filteredTotal = 0;
        nextCursor = null;
        hasMore = false;
        errorMsg = null;
        loading = false;
        loadingMore = false;
        opEntries = [];
        opTotal = 0;
        opFilteredTotal = 0;
        opNextCursor = null;
        opHasMore = false;
        opErrorMsg = null;
        opLoading = false;
        opLoadingMore = false;
        reviewingOp = null;
        confirmDirty = false;
        undoError = null;
        undoSuccess = null;
        return undefined;
      }
      // Hydrate last-known entries synchronously so a revisit renders
      // instantly and the refresh below updates the table in place.
      if (!activeQuery) {
        const cached = reflogCache.get(repo);
        if (cached) applyReflogPage(cached);
      }
      void load();
      const started = inflight;
      if (mode === "ops") {
        if (!activeQuery) {
          const cachedOps = opCache.get(repo);
          if (cachedOps) applyOpPage(cachedOps);
        }
        void loadOps();
      }
      return () => {
        if (inflight === started) {
          started?.cancel();
        }
        loadMoreInflight?.cancel();
        opInflight?.cancel();
        opLoadMoreInflight?.cancel();
      };
    });
  });
</script>

<div class="flex-1 flex flex-col bg-background min-h-0 text-xs font-sans overflow-hidden">
  <div class="gp-header">
    <SettingSegment
      ariaLabel="Reflog source"
      size="sm"
      options={MODE_OPTIONS}
      value={mode}
      onselect={selectMode}
    />
    <span class="min-w-0 flex-1 truncate text-textMuted" role="status">
      {#if mode === "ops"}
        {#if activeQuery}
          {opFilteredTotal} of {plural(opTotal, "snapshot", "snapshots")} match{#if opEntries.length < opFilteredTotal} · showing {opEntries.length}{/if}
        {:else}
          Agent ops · {plural(opTotal, "snapshot", "snapshots")}{#if opTotal > opEntries.length} · showing {opEntries.length}{/if}
        {/if}
      {:else if activeQuery}
        {filteredTotal} of {plural(total, "entry", "entries")} match{#if entries.length < filteredTotal} · showing {entries.length}{/if}
      {:else}
        HEAD's reflog · {plural(total || entries.length, "entry", "entries")}{#if total > entries.length} · showing {entries.length}{/if}
      {/if}
    </span>
    <button type="button" onclick={() => (mode === "ops" ? void loadOps() : void load())} class="gp-btn" data-size="sm">Refresh</button>
  </div>

  <div class="flex-1 min-h-0 flex flex-col">
    {#if mode === "reflog"}
      {#if loading && entries.length === 0}
        <div class="p-4"><Skeleton variant="tree-row" count={6} /></div>
      {:else if errorMsg}
        <div class="p-4">
          <div class="gp-notice" data-tone="unknown" role="alert">
            <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
            <span class="min-w-0 flex-1 break-words">{errorMsg}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
          </div>
        </div>
      {:else if entries.length === 0 && !activeQuery}
        <EmptyState
          icon={History}
          title="No reflog entries"
          hint="Reference updates (commits, checkouts, resets, merges) will appear here."
        />
      {:else if entries.length === 0}
        <EmptyState
          icon={History}
          title="No reflog entries match"
          hint="No entries in HEAD's reflog match the current search. Clear the filter to see all entries."
        />
      {:else}
        <VirtualHistoryList
          mode="table"
          items={entries}
          itemHeight={32}
          colSpan={5}
          getKey={(entry) => entry.selector}
          {hasMore}
          {loadingMore}
          loadMoreLabel="Load older entries"
          statusText={hasMore ? `Showing ${entries.length} of ${activeQuery ? filteredTotal : total} entries` : undefined}
          onLoadMore={() => void loadMore()}
        >
          {#snippet header()}
            <tr>
              <th class="gp-label px-3 py-2">Selector</th>
              <th class="gp-label px-3 py-2">SHA</th>
              <th class="gp-label px-3 py-2">Action</th>
              <th class="gp-label px-3 py-2">Message</th>
              <th class="gp-label px-3 py-2">When</th>
            </tr>
          {/snippet}
          {#snippet row(entry)}
            {@const current = entry.selector === selectedSelector && entry.commit_id === selectedCommitId}
            <tr
              aria-current={current ? "true" : undefined}
              class="group hover:bg-surfaceHover/60 transition-colors focus-within:bg-surfaceHover {current ? 'bg-accent/10' : ''}"
            >
              <td class="px-3 py-1.5 font-mono rounded-l-lg">
                <button
                  type="button"
                  aria-label={`Inspect ${entry.selector}, commit ${shortHash(entry.commit_id, 8)}, ${entry.action}: ${entry.message}, ${formatDate(entry.timestamp)}`}
                  title="Show this commit below, where it can be branched from or reset to"
                  onclick={() => inspectEntry(entry)}
                  class="gp-btn -mx-2.5 font-mono focus-visible:ring-1 focus-visible:ring-accent"
                  data-variant="ghost"
                  data-size="sm"
                >
                  {entry.selector}
                </button>
              </td>
              <td class="px-3 py-1.5 font-mono whitespace-nowrap">
                {shortHash(entry.commit_id, 8)}
                {#if marks.get(entry.commit_id)}
                  {@const mark = marks.get(entry.commit_id)!}
                  <span class="gp-chip ml-1 font-sans" data-tone="danger" title={mark.title}>suspect #{mark.rank}</span>
                {/if}
              </td>
              <td class="px-3 py-1.5 text-textPrimary">{entry.action}</td>
              <td class="px-3 py-1.5 text-textMuted truncate max-w-md">{entry.message}</td>
              <td class="px-3 py-1.5 text-textMuted whitespace-nowrap rounded-r-lg">{formatDate(entry.timestamp)}</td>
            </tr>
          {/snippet}
        </VirtualHistoryList>
      {/if}
    {:else}
      {#if undoSuccess}
        <div class="shrink-0 px-3 pt-2">
          <div class="gp-notice text-meta" data-tone="ok" role="status">
            <span class="min-w-0 flex-1 break-words">{undoSuccess}</span>
          </div>
        </div>
      {/if}
      {#if reviewingOp}
        <div class="gp-card mx-3 mt-2 p-3 flex flex-col gap-2 shrink-0" role="region" aria-label={`Review undo for snapshot #${reviewingOp.seq}`}>
          <div class="flex items-start gap-2">
            <div class="min-w-0 flex-1">
              <div class="text-textPrimary font-medium truncate">
                Review undo · Snapshot #{reviewingOp.seq}
                <span class="ml-1 font-mono text-textMuted">{reviewingOp.op_ref}</span>
              </div>
              <div class="text-textMuted font-mono truncate">{reviewingOp.command}</div>
              {#if reviewingOp.stash_oid}
                <div class="text-meta text-textMuted mt-0.5">
                  Pre-op worktree stash preserved at <span class="font-mono">{shortHash(reviewingOp.stash_oid, 8)}</span>
                </div>
              {/if}
            </div>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={cancelReviewUndo} disabled={undoing}>Cancel</button>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={confirmUndo} disabled={undoing}>
              {undoing ? "Restoring…" : "Confirm undo"}
            </button>
          </div>
          {#if undoError}
            <div class="gp-notice" data-tone="unknown" role="alert">
              <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
              <span class="min-w-0 flex-1 break-words">{undoError}</span>
            </div>
          {/if}
          {#if reviewingOp.refs.length === 0}
            <div class="text-meta text-textMuted">No branch or tag references were recorded in this snapshot.</div>
          {:else}
            <div class="max-h-36 overflow-auto flex flex-col gap-1">
              {#each reviewingOp.refs as refEntry (refEntry.refname)}
                {@const status = diffRefStatus(refEntry)}
                <div class="flex items-center gap-2 text-meta font-mono">
                  <span class="min-w-0 flex-1 truncate text-textPrimary">{refEntry.refname}</span>
                  <span class="shrink-0 text-textMuted">{refEntry.current_oid ? shortHash(refEntry.current_oid, 8) : "deleted"}</span>
                  <span class="shrink-0 text-textMuted">→</span>
                  <span class="shrink-0 text-textPrimary">{shortHash(refEntry.oid, 8)}</span>
                  <span class="gp-chip font-sans shrink-0" data-tone={status === "unchanged" ? "neutral" : "warn"}>{status}</span>
                </div>
              {/each}
            </div>
          {/if}
          <Checkbox
            checked={confirmDirty}
            disabled={undoing}
            onchange={(next) => {
              confirmDirty = next;
            }}
            label="Confirm dirty working tree overwrite if checked-out HEAD moves"
          />
        </div>
      {/if}
      {#if opLoading && opEntries.length === 0}
        <div class="p-4"><Skeleton variant="tree-row" count={6} /></div>
      {:else if opErrorMsg}
        <div class="p-4">
          <div class="gp-notice" data-tone="unknown" role="alert">
            <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
            <span class="min-w-0 flex-1 break-words">{opErrorMsg}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadOps()}>Try again</button>
          </div>
        </div>
      {:else if opEntries.length === 0 && !activeQuery}
        <EmptyState
          icon={RotateCcw}
          title="No agent op snapshots"
          hint="Gated agent Git writes will record restorable ref snapshots under refs/gitpulse/ops."
        />
      {:else if opEntries.length === 0}
        <EmptyState
          icon={RotateCcw}
          title="No agent ops match"
          hint="No snapshots under refs/gitpulse/ops match the current search. Clear the filter to see all snapshots."
        />
      {:else}
        <VirtualHistoryList
          mode="table"
          tableAriaLabel="Agent operation snapshots"
          items={opEntries}
          itemHeight={32}
          colSpan={5}
          getKey={(snap) => snap.op_ref}
          hasMore={opHasMore}
          loadingMore={opLoadingMore}
          loadMoreLabel="Load older snapshots"
          statusText={opHasMore ? `Showing ${opEntries.length} of ${activeQuery ? opFilteredTotal : opTotal} snapshots` : undefined}
          onLoadMore={() => void loadMoreOps()}
        >
          {#snippet header()}
            <tr>
              <th class="gp-label px-3 py-2">Snapshot</th>
              <th class="gp-label px-3 py-2">Command</th>
              <th class="gp-label px-3 py-2">Refs</th>
              <th class="gp-label px-3 py-2">When</th>
              <th class="gp-label px-3 py-2">Undo</th>
            </tr>
          {/snippet}
          {#snippet row(snap)}
            {@const changed = changedRefCount(snap)}
            {@const reviewing = reviewingOp?.seq === snap.seq}
            <tr
              aria-current={reviewing ? "true" : undefined}
              class="group hover:bg-surfaceHover/60 transition-colors focus-within:bg-surfaceHover {reviewing ? 'bg-accent/10' : ''}"
            >
              <td class="px-3 py-1.5 font-mono whitespace-nowrap rounded-l-lg" title={snap.op_ref}>
                #{snap.seq}
                {#if snap.stash_oid}
                  <span class="gp-chip ml-1 font-sans" title={`Worktree snapshot ${snap.stash_oid}`}>worktree stash</span>
                {/if}
              </td>
              <td class="px-3 py-1.5 font-mono text-textPrimary truncate max-w-md">{snap.command}</td>
              <td class="px-3 py-1.5 text-textMuted whitespace-nowrap">
                {changed > 0 ? `${plural(changed, "changed", "changed")} / ${snap.refs.length}` : `${snap.refs.length} matching`}
              </td>
              <td class="px-3 py-1.5 text-textMuted whitespace-nowrap">{formatDate(snap.created_at)}</td>
              <td class="px-3 py-1.5 whitespace-nowrap rounded-r-lg">
                <button
                  type="button"
                  class="gp-btn focus-visible:ring-1 focus-visible:ring-accent"
                  data-size="sm"
                  onclick={() => beginReviewUndo(snap)}
                >
                  {reviewing ? "Close review" : "Review undo"}
                </button>
              </td>
            </tr>
          {/snippet}
        </VirtualHistoryList>
      {/if}
    {/if}
  </div>
</div>
