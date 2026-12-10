<script lang="ts">
  import { onMount } from "svelte";
  import { Activity, FileCode, Pause, Play, RefreshCw, Search } from "@lucide/svelte";
  import {
    formatPayloadBytes,
    getMcpInspectorRecent,
    getMcpInspectorStats,
    parseHighlightedSnippet,
    searchTranscriptFts,
    type McpCallRecord,
    type McpInspectorSnapshot,
    type McpInspectorStats,
    type TranscriptFtsHit,
  } from "../../insights/searchInspector";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let { initialTab = "fts" }: { initialTab?: "fts" | "mcp" } = $props();

  let tabOverride = $state<"fts" | "mcp" | null>(null);
  const tab = $derived(tabOverride ?? initialTab);

  // FTS5 search state
  let query = $state("");
  let ftsLoading = $state(false);
  let ftsError = $state<string | null>(null);
  let hits = $state<TranscriptFtsHit[]>([]);
  let hasSearched = $state(false);

  // MCP inspector state
  let toolFilter = $state("");
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let snapshot = $state<McpInspectorSnapshot | null>(null);
  let stats = $state<McpInspectorStats | null>(null);
  let livePolling = $state(true);
  let selectedKey = $state<string | null>(null);

  const POLL_INTERVAL_MS = 2000;

  function recordKey(entry: McpCallRecord): string {
    return `${entry.seq}:${entry.timestamp}:${entry.tool_name}`;
  }

  const selectedEntry = $derived.by(() => {
    const entries = snapshot?.entries ?? [];
    if (entries.length === 0) return null;
    if (selectedKey) {
      const match = entries.find((entry) => recordKey(entry) === selectedKey);
      if (match) return match;
    }
    return entries[0];
  });

  const sortedToolStats = $derived.by(() => {
    if (!stats) return [];
    return Object.entries(stats.by_tool).sort(([, a], [, b]) => {
      if (b.calls !== a.calls) return b.calls - a.calls;
      return b.avg_latency_ms - a.avg_latency_ms;
    });
  });

  $effect(() => {
    void initialTab;
    tabOverride = null;
  });

  $effect(() => {
    if (tab !== "mcp" || !livePolling) return;
    const timer = setInterval(() => {
      if (!mcpLoading) {
        void refreshInspector(true);
      }
    }, POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  });

  onMount(() => {
    if (tab === "mcp") void refreshInspector();
  });

  async function handleFtsSearch(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !query.trim()) return;
    ftsLoading = true;
    ftsError = null;
    try {
      hits = await searchTranscriptFts(repo, query.trim(), 30);
      hasSearched = true;
    } catch (err) {
      ftsError = formatError(err);
    } finally {
      ftsLoading = false;
    }
  }

  async function refreshInspector(silent = false) {
    if (!silent) mcpLoading = true;
    mcpError = null;
    try {
      const [nextSnapshot, nextStats] = await Promise.all([
        getMcpInspectorRecent(toolFilter || null, 100),
        getMcpInspectorStats(),
      ]);
      snapshot = nextSnapshot;
      stats = nextStats;
      if (
        selectedKey &&
        !nextSnapshot.entries.some((entry) => recordKey(entry) === selectedKey)
      ) {
        selectedKey = nextSnapshot.entries[0] ? recordKey(nextSnapshot.entries[0]) : null;
      }
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      if (!silent) mcpLoading = false;
    }
  }
</script>

<section class="gp-card p-4 flex flex-col gap-3" data-testid="insights-search-inspector" aria-label="Cross-Session Search and MCP Call Inspector">
  <header class="flex items-center justify-between gap-2 flex-wrap">
    <div class="gp-segmented" role="group" aria-label="Insights diagnostics tool">
      <button
        type="button"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-pressed={tab === "fts"}
        data-active={tab === "fts"}
        onclick={() => (tabOverride = "fts")}
      >
        <Search size={12} />
        <span>Cross-Session FTS5 Search</span>
      </button>
      <button
        type="button"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-pressed={tab === "mcp"}
        data-active={tab === "mcp"}
        onclick={() => {
          tabOverride = "mcp";
          if (!snapshot) void refreshInspector();
        }}
      >
        <Activity size={12} />
        <span>Live MCP Call Inspector</span>
      </button>
    </div>
  </header>

  {#if tab === "fts"}
    <form class="flex items-center gap-2" onsubmit={handleFtsSearch}>
      <input
        type="search"
        class="gp-field flex-1"
        placeholder="Which agent session touched auth.rs and why?"
        bind:value={query}
        aria-label="Search cross-session transcripts and ledger"
        data-testid="fts-search-input"
      />
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={ftsLoading || !$currentRepoPath || !query.trim()}
        data-testid="fts-search-btn"
      >
        <Search size={11} />
        <span>{ftsLoading ? "Searching…" : "Search"}</span>
      </button>
    </form>

    {#if ftsError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{ftsError}</div>
    {:else if hasSearched && hits.length === 0}
      <p class="text-meta text-textMuted" data-testid="fts-empty">No matching transcripts, ledger events, or turn checkpoints.</p>
    {:else if hits.length > 0}
      <ul class="flex flex-col gap-2 max-h-80 overflow-y-auto" data-testid="fts-results">
        {#each hits as hit (`${hit.doc_id}:${hit.session_id}`)}
          <li class="gp-card p-2.5 bg-background/40 flex flex-col gap-1" data-testid="fts-hit-row">
            <div class="flex items-center justify-between gap-2 text-micro">
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="gp-chip" data-tone="accent">{hit.source_kind}</span>
                <span class="font-mono text-textPrimary truncate">{hit.session_id}</span>
                {#if hit.file_path}
                  <span class="inline-flex items-center gap-1 font-mono text-textMuted truncate">
                    <FileCode size={10} />
                    {hit.file_path}
                  </span>
                {/if}
              </div>
              <span class="font-mono text-textMuted shrink-0">BM25 {hit.score.toFixed(2)} · {hit.timestamp}</span>
            </div>
            <p class="text-xs text-textPrimary leading-relaxed">
              {#each parseHighlightedSnippet(hit.snippet) as part, idx (`${idx}`)}
                {#if part.highlighted}
                  <mark class="bg-accent/25 text-textPrimary rounded px-0.5">{part.text}</mark>
                {:else}
                  {part.text}
                {/if}
              {/each}
            </p>
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    <div class="flex items-center justify-between gap-2 flex-wrap">
      <div class="flex items-center gap-2 flex-1 min-w-48">
        <input
          type="text"
          class="gp-field flex-1"
          placeholder="Filter by tool name…"
          bind:value={toolFilter}
          aria-label="Filter MCP calls by tool name"
          data-testid="mcp-inspector-filter"
        />
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={livePolling ? "primary" : "ghost"}
          aria-pressed={livePolling}
          onclick={() => {
            livePolling = !livePolling;
            if (livePolling) void refreshInspector(true);
          }}
          data-testid="mcp-inspector-polling-toggle"
        >
          {#if livePolling}
            <Pause size={11} />
            <span>Live</span>
          {:else}
            <Play size={11} />
            <span>Paused</span>
          {/if}
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={mcpLoading}
          onclick={() => void refreshInspector()}
          data-testid="mcp-inspector-refresh"
        >
          <RefreshCw size={11} class={mcpLoading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
      </div>
      {#if snapshot}
        <div class="flex items-center gap-2 text-micro flex-wrap" data-testid="mcp-inspector-summary">
          <span class="gp-chip" data-tone="neutral">{snapshot.total_recorded} recorded</span>
          <span class="gp-chip" data-tone={snapshot.error_count > 0 ? "danger" : "ok"}>{snapshot.error_count} errors</span>
          <span class="gp-chip" data-tone={snapshot.truncated_count > 0 ? "warn" : "neutral"}>{snapshot.truncated_count} truncated</span>
          {#if stats}
            <span class="gp-chip" data-tone="neutral">avg {stats.avg_latency_ms}ms · p95 {stats.p95_latency_ms}ms</span>
          {/if}
        </div>
      {/if}
    </div>

    {#if mcpError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{mcpError}</div>
    {:else if snapshot && snapshot.entries.length === 0}
      <p class="text-meta text-textMuted">No MCP tool calls recorded in the ring buffer yet.</p>
    {:else if snapshot}
      <div class="grid grid-cols-1 lg:grid-cols-12 gap-3" data-testid="mcp-inspector-split">
        <div class="lg:col-span-7 overflow-x-auto max-h-96 overflow-y-auto border border-border/35 rounded-md p-2">
          <table class="w-full text-meta border-collapse" data-testid="mcp-inspector-table">
            <thead>
              <tr class="text-left text-micro text-textMuted">
                <th class="py-1.5 pr-3">Seq</th>
                <th class="py-1.5 pr-3">Tool</th>
                <th class="py-1.5 pr-3">Latency</th>
                <th class="py-1.5 pr-3">Payload</th>
                <th class="py-1.5 pr-3">Status &amp; Bounds</th>
                <th class="py-1.5">Repository</th>
              </tr>
            </thead>
            <tbody>
              {#each snapshot.entries as entry, idx (`${recordKey(entry)}:${idx}`)}
                {@const isSelected = selectedEntry !== null && recordKey(selectedEntry) === recordKey(entry)}
                <tr
                  class="cursor-pointer hover:bg-surfaceHover/40 {isSelected ? 'bg-surfaceHover/60' : ''}"
                  aria-selected={isSelected}
                  onclick={() => (selectedKey = recordKey(entry))}
                  data-testid="mcp-inspector-row"
                >
                  <td class="py-1.5 pr-3 font-mono text-micro text-textMuted">#{entry.seq}</td>
                  <td class="py-1.5 pr-3 font-mono text-xs text-textPrimary">{entry.tool_name}</td>
                  <td class="py-1.5 pr-3 font-mono text-micro">{entry.latency_ms}ms</td>
                  <td class="py-1.5 pr-3 font-mono text-micro">{formatPayloadBytes(entry.payload_bytes)}</td>
                  <td class="py-1.5 pr-3">
                    <div class="flex flex-wrap gap-1">
                      <span class="gp-chip" data-tone={entry.ok ? "ok" : "danger"}>{entry.ok ? "ok" : "error"}</span>
                      {#if entry.deadline_expired}
                        <span class="gp-chip" data-tone="warn" data-testid="badge-deadline-expired">Deadline expired</span>
                      {/if}
                      {#if entry.walk_incomplete}
                        <span class="gp-chip" data-tone="warn" data-testid="badge-walk-incomplete">Walk incomplete</span>
                      {/if}
                      {#if entry.truncated}
                        <span class="gp-chip" data-tone="warn" data-testid="badge-truncated">truncated</span>
                      {/if}
                    </div>
                  </td>
                  <td class="py-1.5 font-mono text-micro text-textMuted truncate max-w-44">{entry.repo_path ?? "—"}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>

        <aside class="lg:col-span-5 flex flex-col gap-3 min-w-0" data-testid="mcp-inspector-detail-pane">
          <div class="gp-card p-3 flex flex-col gap-2" data-testid="mcp-inspector-selected-detail">
            <div class="flex items-center justify-between gap-2">
              <h3 class="text-xs font-medium text-textPrimary">Call Detail</h3>
              {#if selectedEntry}
                <span class="font-mono text-micro text-textMuted">#{selectedEntry.seq} · {selectedEntry.timestamp}</span>
              {/if}
            </div>
            {#if selectedEntry}
              <div class="flex flex-col gap-1.5 text-micro">
                <div class="flex items-center justify-between gap-2">
                  <span class="font-mono text-xs text-textPrimary truncate">{selectedEntry.tool_name}</span>
                  <span class="font-mono text-textMuted shrink-0">
                    {selectedEntry.latency_ms}ms · {formatPayloadBytes(selectedEntry.payload_bytes)}
                  </span>
                </div>
                <div class="font-mono text-textMuted truncate">
                  {selectedEntry.repo_path ?? "No repository path"}
                </div>
                <div class="flex flex-wrap gap-1">
                  <span class="gp-chip" data-tone={selectedEntry.ok ? "ok" : "danger"}>
                    {selectedEntry.ok ? "ok" : "error"}
                  </span>
                  {#if selectedEntry.deadline_expired}
                    <span class="gp-chip" data-tone="warn">Deadline expired</span>
                  {/if}
                  {#if selectedEntry.walk_incomplete}
                    <span class="gp-chip" data-tone="warn">Walk incomplete</span>
                  {/if}
                  {#if selectedEntry.truncated}
                    <span class="gp-chip" data-tone="warn">truncated</span>
                  {/if}
                </div>
                {#if selectedEntry.error}
                  <pre
                    class="mt-1 p-2 rounded border border-border/35 bg-background/40 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words max-h-36 overflow-y-auto"
                    data-testid="mcp-inspector-error-detail"
                  >{selectedEntry.error}</pre>
                {:else}
                  <p class="text-micro text-textMuted" data-testid="mcp-inspector-error-detail">No error reported for this call.</p>
                {/if}
              </div>
            {:else}
              <p class="text-micro text-textMuted">Select a call row to inspect error text and bounds.</p>
            {/if}
          </div>

          <div class="gp-card p-3 flex flex-col gap-2" data-testid="mcp-inspector-stats-pane">
            <div class="flex items-center justify-between gap-2">
              <h3 class="text-xs font-medium text-textPrimary">Per-Tool Latency</h3>
              {#if stats}
                <span class="font-mono text-micro text-textMuted">
                  avg {stats.avg_latency_ms}ms · p95 {stats.p95_latency_ms}ms · {formatPayloadBytes(stats.total_payload_bytes)}
                </span>
              {/if}
            </div>
            {#if sortedToolStats.length > 0}
              <div class="max-h-40 overflow-y-auto">
                <table class="w-full text-micro border-collapse">
                  <thead>
                    <tr class="text-left text-textMuted">
                      <th class="py-1 pr-2">Tool</th>
                      <th class="py-1 pr-2 text-right">Calls</th>
                      <th class="py-1 pr-2 text-right">Err</th>
                      <th class="py-1 pr-2 text-right">Avg</th>
                      <th class="py-1 text-right">Max</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#each sortedToolStats as [toolName, toolStat] (toolName)}
                      <tr class="hover:bg-surfaceHover/40">
                        <td class="py-1 pr-2 font-mono text-textPrimary truncate max-w-36">{toolName}</td>
                        <td class="py-1 pr-2 font-mono text-right">{toolStat.calls}</td>
                        <td class="py-1 pr-2 font-mono text-right">{toolStat.errors}</td>
                        <td class="py-1 pr-2 font-mono text-right">{toolStat.avg_latency_ms}ms</td>
                        <td class="py-1 font-mono text-right">{toolStat.max_latency_ms}ms</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              </div>
            {:else}
              <p class="text-micro text-textMuted">No per-tool latency statistics yet.</p>
            {/if}
          </div>
        </aside>
      </div>
    {/if}
  {/if}
</section>
