<script lang="ts">
  import { ChevronDown, ChevronRight, Filter, History, RefreshCw } from "@lucide/svelte";
  import {
    DEFAULT_ACTION_LOG_PAGE_SIZE,
    fetchActionLogPage,
    groupEventsBySession,
    mergeActionLogPages,
  } from "../../agentHistory/client";
  import type { LedgerEvent } from "../../ledger/types";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let sessionFilter = $state("");
  let actionFilter = $state("");
  let pageSize = $state(DEFAULT_ACTION_LOG_PAGE_SIZE);

  let loading = $state(false);
  let loadingOlder = $state(false);
  let errorMsg = $state<string | null>(null);
  let events = $state<LedgerEvent[]>([]);
  let hasMore = $state(false);
  let collapsed = $state<Record<string, boolean>>({});

  const groups = $derived(groupEventsBySession(events));
  const oldestLoadedId = $derived(
    events.length > 0 ? events[events.length - 1].id : null,
  );
  const observedActions = $derived(
    [...new Set(events.map((e) => e.action))].sort(),
  );

  let lastRepo = $state<string | null>(null);

  $effect(() => {
    const repo = $currentRepoPath;
    if (repo !== lastRepo) {
      lastRepo = repo;
      events = [];
      hasMore = false;
      errorMsg = null;
      if (repo) {
        void loadFirstPage();
      }
    }
  });

  async function loadFirstPage() {
    const repo = $currentRepoPath;
    if (!repo) return;
    loading = true;
    errorMsg = null;
    try {
      const page = await fetchActionLogPage({
        repoPath: repo,
        before: null,
        limit: pageSize,
        sessionId: sessionFilter,
        action: actionFilter,
      });
      events = mergeActionLogPages([], page);
      hasMore = page.length >= pageSize;
    } catch (err) {
      errorMsg = formatError(err);
      events = [];
      hasMore = false;
    } finally {
      loading = false;
    }
  }

  async function loadOlderPage() {
    const repo = $currentRepoPath;
    if (!repo || oldestLoadedId === null || loadingOlder) return;
    loadingOlder = true;
    errorMsg = null;
    try {
      const older = await fetchActionLogPage({
        repoPath: repo,
        before: oldestLoadedId,
        limit: pageSize,
        sessionId: sessionFilter,
        action: actionFilter,
      });
      events = mergeActionLogPages(events, older);
      hasMore = older.length >= pageSize;
    } catch (err) {
      errorMsg = formatError(err);
    } finally {
      loadingOlder = false;
    }
  }

  function toggleGroup(sessionId: string) {
    collapsed = { ...collapsed, [sessionId]: !collapsed[sessionId] };
  }

  function handleFilterSubmit(event: SubmitEvent) {
    event.preventDefault();
    void loadFirstPage();
  }

  function outcomeTone(outcome: string): "ok" | "danger" | "warn" | "neutral" {
    if (outcome === "ok" || outcome === "allowed") return "ok";
    if (outcome === "failed" || outcome === "blocked" || outcome === "error") return "danger";
    if (outcome === "warn" || outcome === "uncertain") return "warn";
    return "neutral";
  }
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3" data-testid="agent-history-action-log">
  <form class="flex items-center gap-2 flex-wrap" onsubmit={handleFilterSubmit}>
    <span class="gp-label flex items-center gap-1.5 mr-1">
      <History size={12} />
      <span>Action log</span>
    </span>
    <input
      type="text"
      class="gp-field min-w-44 flex-1"
      placeholder="Filter by session ID…"
      bind:value={sessionFilter}
      aria-label="Filter action log by session ID"
      data-testid="action-log-session-filter"
    />
    <input
      type="text"
      class="gp-field min-w-44 flex-1"
      placeholder="Filter by action type…"
      list="agent-history-action-types"
      bind:value={actionFilter}
      aria-label="Filter action log by action type"
      data-testid="action-log-action-filter"
    />
    <datalist id="agent-history-action-types">
      {#each observedActions as act (act)}
        <option value={act}></option>
      {/each}
    </datalist>
    <button
      type="submit"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={loading || !$currentRepoPath}
      data-testid="action-log-apply-filter"
    >
      <Filter size={11} />
      <span>Apply</span>
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={() => void loadFirstPage()}
      disabled={loading || !$currentRepoPath}
      data-testid="action-log-refresh"
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </form>

  <div class="flex items-center justify-between gap-2 text-micro text-textMuted flex-wrap">
    <div class="flex items-center gap-2">
      <span class="gp-chip" data-tone="neutral" data-testid="action-log-row-count">
        {events.length} rows loaded
      </span>
      <span class="gp-chip" data-tone="neutral" data-testid="action-log-session-count">
        {groups.length} sessions
      </span>
    </div>
    {#if hasMore}
      <span>More older rows exist in the durable ledger.</span>
    {:else if events.length > 0}
      <span>Reached the start of matching ledger history.</span>
    {/if}
  </div>

  {#if !$currentRepoPath}
    <div class="gp-notice text-meta" data-tone="neutral" role="status">
      Open a repository to inspect its durable action ledger.
    </div>
  {:else if errorMsg}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="action-log-error">
      {errorMsg}
    </div>
  {:else if loading && events.length === 0}
    <p class="text-meta text-textMuted">Loading durable action ledger…</p>
  {:else if events.length === 0}
    <div class="gp-notice text-meta" data-tone="neutral" role="status">
      No durable action log rows match the current filter.
    </div>
  {:else}
    <div class="flex-1 overflow-y-auto flex flex-col gap-2 min-h-0" data-testid="action-log-groups">
      {#each groups as group (group.sessionId)}
        {@const isCollapsed = !!collapsed[group.sessionId]}
        <section class="gp-card p-2.5 flex flex-col gap-2" data-testid="action-log-session-group">
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 text-left"
            onclick={() => toggleGroup(group.sessionId)}
            aria-expanded={!isCollapsed}
          >
            <div class="flex items-center gap-2 min-w-0">
              {#if isCollapsed}
                <ChevronRight size={13} />
              {:else}
                <ChevronDown size={13} />
              {/if}
              <span class="font-mono text-xs text-textPrimary truncate">{group.sessionId}</span>
              <span class="gp-chip" data-tone="neutral">{group.events.length} events</span>
              {#if group.errorCount > 0}
                <span class="gp-chip" data-tone="danger">{group.errorCount} failed</span>
              {/if}
            </div>
            <span class="font-mono text-micro text-textMuted shrink-0">
              #{group.earliestId}–#{group.latestId} · {group.latestTimestamp}
            </span>
          </button>

          {#if !isCollapsed}
            <div class="overflow-x-auto">
              <table class="w-full text-meta border-collapse">
                <thead>
                  <tr class="text-left text-micro text-textMuted">
                    <th class="py-1 pr-3">ID</th>
                    <th class="py-1 pr-3">Time</th>
                    <th class="py-1 pr-3">Action</th>
                    <th class="py-1 pr-3">Outcome</th>
                    <th class="py-1 pr-3">Actor</th>
                    <th class="py-1 pr-3">Object</th>
                    <th class="py-1">Duration</th>
                  </tr>
                </thead>
                <tbody>
                  {#each group.events as row (row.id)}
                    <tr class="hover:bg-surfaceHover/40" data-testid="action-log-row">
                      <td class="py-1 pr-3 font-mono text-micro text-textMuted">#{row.id}</td>
                      <td class="py-1 pr-3 font-mono text-micro text-textMuted whitespace-nowrap">{row.ts_utc}</td>
                      <td class="py-1 pr-3 font-mono text-xs text-textPrimary">{row.action}</td>
                      <td class="py-1 pr-3">
                        <span class="gp-chip" data-tone={outcomeTone(row.outcome)}>{row.outcome}</span>
                      </td>
                      <td class="py-1 pr-3 font-mono text-micro text-textMuted">
                        {row.actor_id ? `${row.actor_kind}:${row.actor_id}` : row.actor_kind}
                      </td>
                      <td class="py-1 pr-3 font-mono text-micro text-textPrimary truncate max-w-72" title={row.object ?? ""}>
                        {row.object ?? "—"}
                      </td>
                      <td class="py-1 font-mono text-micro text-textMuted">
                        {row.duration_ms !== null ? `${row.duration_ms}ms` : "—"}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </section>
      {/each}

      {#if hasMore}
        <div class="flex justify-center py-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => void loadOlderPage()}
            disabled={loadingOlder}
            data-testid="action-log-load-older"
          >
            {loadingOlder ? "Loading older rows…" : `Load older (${pageSize} rows)`}
          </button>
        </div>
      {/if}
    </div>
  {/if}
</div>
