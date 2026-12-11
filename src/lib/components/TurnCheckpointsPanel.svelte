<script lang="ts">
  import { untrack } from "svelte";
  import { ArrowLeft, Filter, History, RefreshCw, ShieldAlert } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import { shortHash } from "../format";
  import UnifiedPatchView from "./UnifiedPatchView.svelte";
  import VirtualHistoryList from "./VirtualHistoryList.svelte";
  import {
    diffTurnCheckpoint,
    formatOmissionSummary,
    formatRelativeTurnTime,
    listTurnCheckpoints,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointList,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  interface Props {
    repoPath: string | null;
  }

  const TURN_PAGE_SIZE = 50;
  const SEARCH_DEBOUNCE_MS = 180;

  let { repoPath }: Props = $props();

  let listData = $state<TurnCheckpointList | null>(null);
  let entries = $state<TurnCheckpointSummary[]>([]);
  let total = $state(0);
  let filteredTotal = $state(0);
  let nextCursor = $state<string | null>(null);
  let hasMore = $state(false);
  let loading = $state(false);
  let loadingMore = $state(false);
  let loadError = $state<string | null>(null);
  let query = $state("");
  let activeQuery = $state("");

  let selected = $state<TurnCheckpointSummary | null>(null);
  let againstPrevious = $state(false);
  let diffData = $state<TurnCheckpointDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);

  let listGuard: AsyncGuard | null = null;
  let loadMoreGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;

  function previousIdFor(turnId: string): string | null {
    const idx = entries.findIndex((item) => item.id === turnId);
    if (idx === -1 || idx + 1 >= entries.length) return null;
    return entries[idx + 1].id;
  }

  const previousTurnId = $derived(selected ? previousIdFor(selected.id) : null);

  async function refresh(queryOverride?: string) {
    if (!repoPath) {
      listData = null;
      entries = [];
      total = 0;
      filteredTotal = 0;
      nextCursor = null;
      hasMore = false;
      return;
    }
    const q = (queryOverride ?? activeQuery).trim();
    listGuard?.cancel();
    loadMoreGuard?.cancel();
    const guard = createAsyncGuard();
    listGuard = guard;
    loading = true;
    loadingMore = false;
    loadError = null;
    try {
      const next = await listTurnCheckpoints(repoPath, TURN_PAGE_SIZE, q ? { query: q } : {});
      if (guard.isLive()) {
        listData = next;
        entries = next.entries;
        total = next.total;
        filteredTotal = next.filtered_total;
        nextCursor = next.next_cursor;
        hasMore = next.has_more;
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

  async function loadMore() {
    if (!repoPath || !nextCursor || loading || loadingMore) return;
    const q = activeQuery.trim();
    loadMoreGuard?.cancel();
    const guard = createAsyncGuard();
    loadMoreGuard = guard;
    loadingMore = true;
    try {
      const next = await listTurnCheckpoints(repoPath, TURN_PAGE_SIZE, {
        beforeId: nextCursor,
        ...(q ? { query: q } : {}),
      });
      if (!guard.isLive()) return;
      const seen = new Set(entries.map((item) => item.id));
      const appended = next.entries.filter((item) => !seen.has(item.id));
      entries = [...entries, ...appended];
      listData = { ...next, entries };
      total = next.total;
      if (!q) {
        filteredTotal = next.total;
      } else {
        filteredTotal = Math.max(filteredTotal, entries.length);
      }
      nextCursor = next.next_cursor;
      hasMore = next.has_more;
    } catch (err) {
      if (guard.isLive()) loadError = describeError(err, "history");
    } finally {
      if (guard.isLive()) loadingMore = false;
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

  $effect(() => {
    void repoPath;
    backToList();
    listData = null;
    entries = [];
    total = 0;
    filteredTotal = 0;
    nextCursor = null;
    hasMore = false;
    query = "";
    activeQuery = "";
    void refresh("");
    return () => {
      listGuard?.cancel();
      loadMoreGuard?.cancel();
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    const nextQuery = query.trim();
    return untrack(() => {
      if (nextQuery === activeQuery) return;
      const timer = setTimeout(() => {
        activeQuery = nextQuery;
        void refresh(nextQuery);
      }, SEARCH_DEBOUNCE_MS);
      return () => clearTimeout(timer);
    });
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
      {#if total > 0}
        <span class="shrink-0 text-micro text-textMuted" role="status">
          {#if activeQuery}
            {filteredTotal}/{total}
          {:else}
            {entries.length}/{total}
          {/if}
        </span>
      {/if}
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

    {#if loading && !listData}
      <div class="flex-1 min-h-0 p-2 text-micro text-textMuted">Loading turn checkpoints…</div>
    {:else if loadError}
      <div class="flex-1 min-h-0 p-1.5">
        <div class="gp-notice m-1 space-y-1.5" data-tone="danger" role="alert">
          <div>{loadError}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
        </div>
      </div>
    {:else if entries.length === 0}
      <div class="flex-1 min-h-0 flex flex-col items-center justify-center gap-1.5 p-4 text-center text-micro text-textMuted">
        <History size={16} />
        <span>{activeQuery ? "No turns match filter." : "No turn checkpoints recorded yet."}</span>
        <span class="opacity-75">Agent turn snapshots appear under <code>refs/gitpulse/turns/</code>.</span>
      </div>
    {:else}
      <VirtualHistoryList
        mode="list"
        listClass="p-1.5 space-y-1"
        items={entries}
        itemHeight={56}
        getKey={(entry) => entry.id}
        {hasMore}
        {loadingMore}
        loadMoreLabel="Load older turns"
        statusText={hasMore ? `Showing ${entries.length} of ${activeQuery ? filteredTotal : total} checkpoints` : undefined}
        onLoadMore={() => void loadMore()}
      >
        {#snippet row(entry)}
          {@const omitted = totalOmittedFiles(entry.omissions)}
          <button
            type="button"
            class="w-full rounded border border-border/65 bg-background/60 px-2 py-1.5 text-left hover:border-accent/65 focus-visible:ring-1 focus-visible:ring-accent transition-colors space-y-1"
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
        {/snippet}
      </VirtualHistoryList>
    {/if}
  {/if}
</div>
