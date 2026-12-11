<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { Activity, RefreshCw, X } from "@lucide/svelte";
  import { formatRelativeTime } from "../format";
  import { LAYERS } from "../ui/layers";
  import {
    EVENTS_PAGE_SIZE,
    explainError,
    listBoardEvents,
    type BoardEvent,
  } from "../workbench/client";
  import {
    ACTIVITY_FILTER_LABELS,
    eventSubject,
    eventTaskId,
    formatEventKind,
    matchesActivityFilter,
    mergeBoardEvents,
    type ActivityFilter,
  } from "../workbench/boardActivity";

  const FILTERS: readonly ActivityFilter[] = ["all", "items", "runs", "enhancements", "workspaces", "other"];

  let {
    onopen,
    onclose,
  }: {
    onopen: (taskId: string) => Promise<void>;
    onclose: () => void;
  } = $props();

  let events = $state<BoardEvent[]>([]);
  let filter = $state<ActivityFilter>("all");
  let loading = $state(false);
  let loadingMore = $state(false);
  let error = $state("");
  let hasMore = $state(false);
  let nextCursor = $state<number>(0);
  let requestToken = 0;

  const visibleEvents = $derived(events.filter((ev) => matchesActivityFilter(ev, filter)));

  async function loadInitial() {
    const token = ++requestToken;
    loading = true;
    error = "";
    try {
      const page = await listBoardEvents({ limit: EVENTS_PAGE_SIZE, after: 0 });
      if (token !== requestToken) return;
      events = mergeBoardEvents([], page.items);
      hasMore = page.has_more;
      nextCursor = page.next_cursor;
    } catch (cause) {
      if (token !== requestToken) return;
      error = explainError(cause);
    } finally {
      if (token === requestToken) loading = false;
    }
  }

  async function loadMore() {
    if (loadingMore || !hasMore) return;
    const token = requestToken;
    loadingMore = true;
    error = "";
    try {
      const page = await listBoardEvents({ limit: EVENTS_PAGE_SIZE, after: nextCursor });
      if (token !== requestToken) return;
      events = mergeBoardEvents(events, page.items);
      hasMore = page.has_more;
      nextCursor = page.next_cursor;
    } catch (cause) {
      if (token !== requestToken) return;
      error = explainError(cause);
    } finally {
      if (token === requestToken) loadingMore = false;
    }
  }

  async function handleSelect(ev: BoardEvent) {
    const taskId = eventTaskId(ev);
    if (!taskId) return;
    await onopen(taskId);
  }

  onMount(() => {
    untrack(() => {
      void loadInitial();
    });
  });
</script>

<svelte:window onkeydown={(e) => { if (e.key === "Escape") onclose(); }} />

<div
  class="activity-backdrop"
  style="z-index: {LAYERS.MODAL}"
  role="presentation"
  onclick={(e) => { if (e.target === e.currentTarget) onclose(); }}
>
  <aside
    class="activity-drawer gp-glass bg-surface"
    aria-label="Board activity"
    data-testid="board-activity-drawer"
  >
    <header class="activity-head">
      <div class="activity-title">
        <Activity size={14} aria-hidden="true" />
        <h2>Activity</h2>
      </div>
      <div class="activity-controls">
        <select
          class="gp-select"
          aria-label="Filter activity by kind"
          data-testid="board-activity-filter"
          bind:value={filter}
        >
          {#each FILTERS as kind (kind)}
            <option value={kind}>{ACTIVITY_FILTER_LABELS[kind]}</option>
          {/each}
        </select>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Refresh activity"
          title="Refresh"
          disabled={loading}
          onclick={() => void loadInitial()}
        >
          <RefreshCw size={12} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close activity"
          title="Close"
          onclick={onclose}
        >
          <X size={13} />
        </button>
      </div>
    </header>

    <div class="activity-body">
      {#if error}
        <div class="gp-notice gp-notice-error" role="alert">
          <span>{error}</span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadInitial()}>Refresh</button>
        </div>
      {/if}

      {#if loading && events.length === 0}
        <p class="activity-empty">Loading board activity…</p>
      {:else if visibleEvents.length === 0}
        <p class="activity-empty">
          {events.length === 0 ? "No board activity recorded yet." : "No activity matches this filter."}
        </p>
      {:else}
        <ul class="activity-list" data-testid="board-activity-list">
          {#each visibleEvents as ev (ev.sequence)}
            {@const taskId = eventTaskId(ev)}
            <li>
              {#if taskId}
                <button
                  type="button"
                  class="activity-row clickable transition-colors"
                  data-testid="board-activity-row"
                  onclick={() => void handleSelect(ev)}
                >
                  <div class="row-top">
                    <span class="gp-chip" data-tone="neutral">{formatEventKind(ev.kind)}</span>
                    <span class="row-time">{formatRelativeTime(Math.floor(ev.at / 1000))}</span>
                  </div>
                  <div class="row-subject">{eventSubject(ev)}</div>
                  <div class="row-meta font-mono">Rev {ev.revision} · #{ev.sequence}</div>
                </button>
              {:else}
                <div class="activity-row" data-testid="board-activity-row">
                  <div class="row-top">
                    <span class="gp-chip" data-tone="neutral">{formatEventKind(ev.kind)}</span>
                    <span class="row-time">{formatRelativeTime(Math.floor(ev.at / 1000))}</span>
                  </div>
                  <div class="row-subject">{eventSubject(ev)}</div>
                  <div class="row-meta font-mono">Rev {ev.revision} · #{ev.sequence}</div>
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    {#if hasMore}
      <footer class="activity-foot">
        <button
          type="button"
          class="gp-btn"
          disabled={loadingMore}
          data-testid="board-activity-load-more"
          onclick={() => void loadMore()}
        >
          {loadingMore ? "Loading…" : "Load more"}
        </button>
      </footer>
    {/if}
  </aside>
</div>

<style>
  .activity-backdrop {
    position: fixed;
    inset: 0;
    background: rgb(var(--c-bg) / 0.5);
    display: flex;
    justify-content: flex-end;
  }
  .activity-drawer {
    width: 420px;
    max-width: 92vw;
    height: 100%;
    display: flex;
    flex-direction: column;
    border-left: 1px solid rgb(var(--c-border) / 0.65);
    color: rgb(var(--c-text));
  }
  .activity-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 14px 16px;
    border-bottom: 1px solid rgb(var(--c-border) / 0.35);
    flex-shrink: 0;
  }
  .activity-title {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .activity-title h2 {
    margin: 0;
    font-size: var(--text-base);
    font-weight: 600;
  }
  .activity-controls {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .activity-body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 12px 14px;
  }
  .activity-empty {
    margin: 16px 4px;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .activity-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .activity-row {
    width: 100%;
    text-align: left;
    padding: 9px 10px;
    border-radius: var(--gp-r-md);
    border: 1px solid rgb(var(--c-border) / 0.35);
    background: rgb(var(--c-bg) / 0.5);
    color: inherit;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .activity-row.clickable {
    cursor: pointer;
  }
  .activity-row.clickable:hover {
    background: rgb(var(--c-surface-hover));
    border-color: rgb(var(--c-accent) / 0.65);
  }
  .row-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .row-time {
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .row-subject {
    font-size: var(--text-meta);
    font-weight: 500;
    color: rgb(var(--c-text));
    overflow-wrap: anywhere;
  }
  .row-meta {
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .activity-foot {
    padding: 10px 16px;
    border-top: 1px solid rgb(var(--c-border) / 0.35);
    display: flex;
    justify-content: center;
    flex-shrink: 0;
  }
</style>
