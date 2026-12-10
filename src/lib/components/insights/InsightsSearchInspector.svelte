<script lang="ts">
  import { onMount } from "svelte";
  import { Activity, FileCode, Play, RefreshCw, Search } from "@lucide/svelte";
  import {
    formatPayloadBytes,
    getMcpInspectorRecent,
    getMcpInspectorStats,
    parseHighlightedSnippet,
    searchTranscriptFts,
    type McpInspectorSnapshot,
    type McpInspectorStatsResponse,
    type TranscriptFtsHit,
  } from "../../insights/searchInspector";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";
  import SessionReplayPanel from "./SessionReplayPanel.svelte";

  let { initialTab = "fts" }: { initialTab?: "fts" | "mcp" } = $props();

  let tabOverride = $state<"fts" | "mcp" | null>(null);
  const tab = $derived(tabOverride ?? initialTab);

  // FTS5 search & Session Replay state
  let query = $state("");
  let ftsLoading = $state(false);
  let ftsError = $state<string | null>(null);
  let hits = $state<TranscriptFtsHit[]>([]);
  let hasSearched = $state(false);
  let selectedSessionId = $state<string | null>(null);

  // MCP inspector & stats state
  let toolFilter = $state("");
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let snapshot = $state<McpInspectorSnapshot | null>(null);
  let mcpStats = $state<McpInspectorStatsResponse | null>(null);

  $effect(() => {
    void initialTab;
    tabOverride = null;
  });

  onMount(() => {
    void refreshMcpStats();
    if (tab === "mcp") void refreshInspector();
  });

  async function refreshMcpStats() {
    try {
      mcpStats = await getMcpInspectorStats($currentRepoPath ?? null, selectedSessionId, 20);
    } catch {
      // Non-fatal: summary strip degrades cleanly when stats cannot be loaded.
    }
  }

  async function handleFtsSearch(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !query.trim()) return;
    ftsLoading = true;
    ftsError = null;
    selectedSessionId = null;
    try {
      hits = await searchTranscriptFts(repo, query.trim(), 30);
      hasSearched = true;
      void refreshMcpStats();
    } catch (err) {
      ftsError = formatError(err);
    } finally {
      ftsLoading = false;
    }
  }

  function openSessionReplay(sessionId: string) {
    selectedSessionId = sessionId;
    void refreshMcpStats();
  }

  async function refreshInspector() {
    mcpLoading = true;
    mcpError = null;
    try {
      const [recent, stats] = await Promise.all([
        getMcpInspectorRecent(toolFilter || null, 100),
        getMcpInspectorStats($currentRepoPath ?? null, selectedSessionId, 20),
      ]);
      snapshot = recent;
      mcpStats = stats;
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      mcpLoading = false;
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
        <span>Cross-Session FTS5 Search &amp; Replay</span>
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

    {#if mcpStats}
      <div
        class="flex items-center gap-1.5 flex-wrap text-micro"
        data-testid="mcp-health-summary-strip"
        aria-label="MCP Health Summary"
      >
        <span class="gp-chip" data-tone="neutral" data-testid="mcp-stat-total">
          MCP {mcpStats.live.total_recorded} calls
        </span>
        <span class="gp-chip font-mono" data-tone="neutral" data-testid="mcp-stat-p95">
          p95 {mcpStats.live.p95_latency_ms}ms
        </span>
        <span
          class="gp-chip"
          data-tone={mcpStats.live.error_count > 0 ? "danger" : "ok"}
          data-testid="mcp-stat-errors"
        >
          {mcpStats.live.error_count} errors
        </span>
        <span
          class="gp-chip"
          data-tone={mcpStats.live.deadline_expired_count > 0 ? "warn" : "neutral"}
          data-testid="mcp-stat-deadline-expired"
        >
          {mcpStats.live.deadline_expired_count} deadline expired
        </span>
        <span
          class="gp-chip"
          data-tone={mcpStats.live.walk_incomplete_count > 0 ? "warn" : "neutral"}
          data-testid="mcp-stat-walk-incomplete"
        >
          {mcpStats.live.walk_incomplete_count} incomplete walks
        </span>
        {#if mcpStats.historical.length > 0}
          <span class="gp-chip" data-tone="accent" data-testid="mcp-stat-rollups">
            {mcpStats.historical.length} rollups
          </span>
        {/if}
      </div>
    {/if}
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

    {#if selectedSessionId && $currentRepoPath}
      <SessionReplayPanel
        repoPath={$currentRepoPath}
        sessionId={selectedSessionId}
        onBack={() => (selectedSessionId = null)}
      />
    {:else if ftsError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{ftsError}</div>
    {:else if hasSearched && hits.length === 0}
      <p class="text-meta text-textMuted" data-testid="fts-empty">No matching transcripts, ledger events, or turn checkpoints.</p>
    {:else if hits.length > 0}
      <ul class="flex flex-col gap-2 max-h-80 overflow-y-auto" data-testid="fts-results">
        {#each hits as hit (`${hit.doc_id}:${hit.session_id}`)}
          <li>
            <button
              type="button"
              class="w-full text-left gp-card p-2.5 bg-background/40 hover:bg-surfaceHover/40 flex flex-col gap-1 transition-colors"
              onclick={() => openSessionReplay(hit.session_id)}
              data-testid="fts-hit-row"
            >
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
                <div class="flex items-center gap-2 shrink-0">
                  <span class="font-mono text-textMuted">BM25 {hit.score.toFixed(2)} · {hit.timestamp}</span>
                  <span class="gp-chip inline-flex items-center gap-1" data-tone="ok">
                    <Play size={9} />
                    Replay
                  </span>
                </div>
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
            </button>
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
          disabled={mcpLoading}
          onclick={() => void refreshInspector()}
          data-testid="mcp-inspector-refresh"
        >
          <RefreshCw size={11} class={mcpLoading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
      </div>
      {#if snapshot}
        <div class="flex items-center gap-2 text-micro" data-testid="mcp-inspector-summary">
          <span class="gp-chip" data-tone="neutral">{snapshot.total_recorded} recorded</span>
          <span class="gp-chip" data-tone={snapshot.error_count > 0 ? "danger" : "ok"}>{snapshot.error_count} errors</span>
          <span class="gp-chip" data-tone={snapshot.truncated_count > 0 ? "warn" : "neutral"}>{snapshot.truncated_count} truncated</span>
        </div>
      {/if}
    </div>

    {#if mcpError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{mcpError}</div>
    {:else if snapshot && snapshot.entries.length === 0}
      <p class="text-meta text-textMuted">No MCP tool calls recorded in the ring buffer yet.</p>
    {:else if snapshot}
      <div class="overflow-x-auto max-h-80 overflow-y-auto">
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
            {#each snapshot.entries as entry (entry.seq)}
              <tr class="hover:bg-surfaceHover/40" data-testid="mcp-inspector-row">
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
    {/if}
  {/if}
</section>
