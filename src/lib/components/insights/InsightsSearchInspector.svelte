<script lang="ts">
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { onMount } from "svelte";
  import {
    Activity,
    ChevronDown,
    ChevronRight,
    FileCode,
    GitCompare,
    Pause,
    Play,
    RefreshCw,
    Search,
    Terminal,
    X,
  } from "@lucide/svelte";
  import {
    checkpointIdFromDocId,
    filterHitsBySourceKind,
    formatPayloadBytes,
    getMcpInspectorRecent,
    getMcpInspectorStats,
    parseHighlightedSnippet,
    relativeFilePathForRepo,
    searchTranscriptFtsAcrossRepos,
    type McpCallRecord,
    type McpInspectorSnapshot,
    type McpInspectorStats,
    type RepoSearchTarget,
    type ScopedTranscriptFtsHit,
    type SearchScope,
    type SourceKindFilter,
  } from "../../insights/searchInspector";
  import {
    diffTurnCheckpoint,
    type TurnCheckpointDiff,
  } from "../../diff/turnCheckpoints";
  import {
    readSavedTranscript,
    transcriptNotices,
    transcriptPlainText,
    type SavedTranscript,
  } from "../../terminal/savedTranscript";
  import { harnessStore } from "../../stores/harnessStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";

  let { initialTab = "fts" }: { initialTab?: "fts" | "mcp" } = $props();

  let tabOverride = $state<"fts" | "mcp" | null>(null);
  const tab = $derived(tabOverride ?? initialTab);

  // FTS5 search state
  let query = $state("");
  let scope = $state<SearchScope>("current");
  let sourceFilter = $state<SourceKindFilter>("all");
  let ftsLoading = $state(false);
  let ftsRefreshing = $state(false);
  let ftsError = $state<string | null>(null);
  let hits = $state<ScopedTranscriptFtsHit[]>([]);
  let backfillPending = $state(false);
  let hasSearched = $state(false);

  // Inline inspection drawers (checkpoint diff or saved session transcript)
  let activeCheckpoint = $state<{
    hit: ScopedTranscriptFtsHit;
    checkpointId: string;
    loading: boolean;
    error: string | null;
    diff: TurnCheckpointDiff | null;
  } | null>(null);

  let activeTranscript = $state<{
    hit: ScopedTranscriptFtsHit;
    loading: boolean;
    result: SavedTranscript | null;
  } | null>(null);

  // MCP inspector state
  let toolFilter = $state("");
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let snapshot = $state<McpInspectorSnapshot | null>(null);
  let stats = $state<McpInspectorStats | null>(null);
  let livePolling = $state(true);
  let showToolMetrics = $state(false);
  let expandedSeq = $state<number | null>(null);

  const toolEntries = $derived(
    stats
      ? Object.entries(stats.by_tool).sort((a, b) => b[1].calls - a[1].calls || a[0].localeCompare(b[0]))
      : [],
  );

  const filteredHits = $derived(filterHitsBySourceKind(hits, sourceFilter));
  const openRepoTargets = $derived.by<RepoSearchTarget[]>(() => {
    const tabs = $repoStore.openTabs ?? [];
    if (tabs.length > 0) {
      return tabs.map((t) => ({
        path: t.path,
        label: t.label || t.name,
        family: t.family ?? null,
      }));
    }
    return $currentRepoPath ? [{ path: $currentRepoPath }] : [];
  });
  const canSearch = $derived(
    Boolean(query.trim()) &&
      (scope === "all" ? openRepoTargets.length > 0 : Boolean($currentRepoPath)),
  );

  const SOURCE_FILTER_OPTIONS: readonly { id: SourceKindFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "transcript", label: "Transcripts" },
    { id: "ledger", label: "Ledger" },
    { id: "turn_checkpoint", label: "Checkpoints" },
  ];

  $effect(() => {
    void initialTab;
    tabOverride = null;
  });

  // Poll snapshot + aggregate stats every 2s while on the MCP tab in Live mode.
  // Automatically clears the interval when paused, switched to FTS, or unmounted.
  $effect(() => {
    if (tab !== "mcp" || !livePolling) return;
    return createAdaptiveTimer(() => {
      if (!mcpLoading) {
        void refreshInspector({ silent: true });
      }
    }, 2000);
  });

  onMount(() => {
    if (tab === "mcp") void refreshInspector();
  });

  async function handleFtsSearch(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) return;
    await runFtsSearch(trimmed);
  }

  /** Runs the scoped search for `trimmed`; shared by Search and Refresh. */
  async function runFtsSearch(trimmed: string) {
    const targets: RepoSearchTarget[] =
      scope === "all"
        ? openRepoTargets
        : $currentRepoPath
          ? [
              openRepoTargets.find((t) => t.path === $currentRepoPath) ?? {
                path: $currentRepoPath,
              },
            ]
          : [];
    if (targets.length === 0) return;

    ftsLoading = true;
    ftsError = null;
    try {
      const result = await searchTranscriptFtsAcrossRepos(targets, trimmed, 30);
      hits = result.hits;
      backfillPending = result.backfillPending;
      hasSearched = true;
      if (result.hits.length === 0 && result.errors.length > 0) {
        ftsError = formatError(result.errors[0].error);
      }
    } catch (err) {
      ftsError = formatError(err);
    } finally {
      ftsLoading = false;
    }
  }

  /**
   * Forces a transcript catch-up for the current repository, then re-runs the
   * active search so freshly ingested agent activity shows up without a reload.
   */
  async function refreshFtsIndex() {
    const repo = $currentRepoPath;
    if (!repo || ftsRefreshing) return;
    ftsRefreshing = true;
    ftsError = null;
    try {
      const summary = await harnessStore.catchUp(repo, { force: true });
      if ($currentRepoPath !== repo) return;
      const errorText = summary?.error || (summary === null ? $harnessStore.catchUp?.error : "");
      const trimmed = query.trim();
      if (trimmed) {
        await runFtsSearch(trimmed);
      }
      // Report a catch-up that ran but failed after the search, which resets
      // `ftsError` itself.
      if (errorText) {
        ftsError = errorText;
      }
    } catch (err) {
      if ($currentRepoPath !== repo) return;
      ftsError = formatError(err);
    } finally {
      ftsRefreshing = false;
    }
  }

  async function openHitFileDiff(hit: ScopedTranscriptFtsHit) {
    if (!hit.file_path) return;
    const relPath = relativeFilePathForRepo(hit.repoPath, hit.file_path);
    if ($currentRepoPath && hit.repoPath !== $currentRepoPath) {
      await repoStore.openRepo(hit.repoPath, {
        onReady: () => {
          void repoStore.selectFileDiff(relPath, false);
        },
      });
      return;
    }
    await repoStore.selectFileDiff(relPath, false);
  }

  async function openHitCheckpointDiff(hit: ScopedTranscriptFtsHit) {
    const checkpointId = checkpointIdFromDocId(hit.doc_id);
    if (!checkpointId) return;
    activeTranscript = null;
    activeCheckpoint = {
      hit,
      checkpointId,
      loading: true,
      error: null,
      diff: null,
    };
    try {
      const diff = await diffTurnCheckpoint(hit.repoPath, checkpointId, null);
      if (activeCheckpoint?.checkpointId === checkpointId) {
        activeCheckpoint = {
          hit,
          checkpointId,
          loading: false,
          error: null,
          diff,
        };
      }
    } catch (err) {
      if (activeCheckpoint?.checkpointId === checkpointId) {
        activeCheckpoint = {
          hit,
          checkpointId,
          loading: false,
          error: formatError(err),
          diff: null,
        };
      }
    }
  }

  async function openHitTranscript(hit: ScopedTranscriptFtsHit) {
    if (!hit.session_id) return;
    activeCheckpoint = null;
    activeTranscript = {
      hit,
      loading: true,
      result: null,
    };
    const result = await readSavedTranscript(hit.session_id, { redact: true });
    if (activeTranscript?.hit.doc_id === hit.doc_id) {
      activeTranscript = {
        hit,
        loading: false,
        result,
      };
    }
  }

  async function refreshInspector(options: { silent?: boolean } = {}) {
    if (!options.silent) {
      mcpLoading = true;
    }
    mcpError = null;
    try {
      const [nextSnapshot, nextStats] = await Promise.all([
        getMcpInspectorRecent(toolFilter || null, 100),
        getMcpInspectorStats(),
      ]);
      snapshot = nextSnapshot;
      stats = nextStats;
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      if (!options.silent) {
        mcpLoading = false;
      }
    }
  }

  function hasExpandableError(entry: McpCallRecord): boolean {
    return !entry.ok && Boolean(entry.error);
  }

  function toggleErrorRow(entry: McpCallRecord) {
    if (!hasExpandableError(entry)) return;
    expandedSeq = expandedSeq === entry.seq ? null : entry.seq;
  }
</script>

<section
  class="flex-1 min-h-0 overflow-y-auto p-4 flex flex-col gap-3"
  data-testid="insights-search-inspector"
  aria-label="Session Search and MCP Call Inspector"
>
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
        <span>Agent Session Search</span>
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
        <span>MCP Call Inspector</span>
      </button>
    </div>

    {#if tab === "fts"}
      <div class="gp-segmented" role="group" aria-label="Search repository scope">
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={scope === "current"}
          data-active={scope === "current"}
          data-testid="fts-scope-current"
          onclick={() => (scope = "current")}
        >
          Current repository
        </button>
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={scope === "all"}
          data-active={scope === "all"}
          data-testid="fts-scope-all"
          onclick={() => (scope = "all")}
        >
          All open repositories ({openRepoTargets.length})
        </button>
      </div>
    {/if}
  </header>

  {#if tab === "fts"}
    <form class="flex items-center gap-2" onsubmit={handleFtsSearch}>
      <input
        type="search"
        class="gp-field flex-1"
        placeholder={'Try "auth.rs" retry or "oauth" OR billing'}
        bind:value={query}
        aria-label="Search agent session transcripts and activity"
        data-testid="fts-search-input"
      />
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={ftsLoading || ftsRefreshing || !canSearch}
        data-testid="fts-search-btn"
      >
        <Search size={11} />
        <span>{ftsLoading ? "Searching…" : "Search"}</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={ftsRefreshing || ftsLoading || !$currentRepoPath}
        onclick={() => void refreshFtsIndex()}
        title="Run transcript catch-up and refresh provenance search index"
        data-testid="fts-refresh-btn"
      >
        <RefreshCw size={11} class={ftsRefreshing ? "animate-spin" : ""} />
        <span>{ftsRefreshing ? "Refreshing…" : "Refresh"}</span>
      </button>
    </form>

    <div class="flex items-center justify-between gap-2 flex-wrap">
      <div class="flex items-center gap-1.5 flex-wrap" role="group" aria-label="Filter results by source kind">
        {#each SOURCE_FILTER_OPTIONS as option (option.id)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant={sourceFilter === option.id ? "primary" : "ghost"}
            aria-pressed={sourceFilter === option.id}
            data-testid={`fts-filter-${option.id}`}
            onclick={() => (sourceFilter = option.id)}
          >
            {option.label}
          </button>
        {/each}
      </div>
      {#if hasSearched}
        <span class="text-micro text-textMuted font-mono" data-testid="fts-hit-count">
          {filteredHits.length} {filteredHits.length === 1 ? "hit" : "hits"}
        </span>
      {/if}
    </div>

    {#if backfillPending}
      <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="fts-backfill-notice">
        Backfill is still catching up with older ledger history. Run search again to index the next batch.
      </div>
    {/if}

    {#if ftsError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{ftsError}</div>
    {:else if hasSearched && filteredHits.length === 0}
      <p class="text-meta text-textMuted" data-testid="fts-empty">
        No matching session transcripts or activity records.
      </p>
    {:else if filteredHits.length > 0}
      <ul class="flex flex-col gap-2" data-testid="fts-results">
        {#each filteredHits as hit (`${hit.anchorPath}:${hit.doc_id}:${hit.session_id}`)}
          {@const checkpointId = hit.source_kind === "turn_checkpoint" ? checkpointIdFromDocId(hit.doc_id) : null}
          <li class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="fts-hit-row">
            <div class="flex items-center justify-between gap-2 text-micro flex-wrap">
              <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
                <span class="gp-chip" data-tone="accent">{hit.source_kind}</span>
                {#if scope === "all"}
                  <span class="gp-chip" data-tone="neutral">{hit.repoLabel}</span>
                {/if}
                <span class="font-mono text-textPrimary truncate">{hit.session_id}</span>
                {#if hit.file_path}
                  <span class="inline-flex items-center gap-1 font-mono text-textMuted truncate">
                    <FileCode size={10} />
                    {hit.file_path}
                  </span>
                {/if}
              </div>
              <span class="font-mono text-textMuted shrink-0">
                Relevance {hit.score.toFixed(2)} · {hit.timestamp}
              </span>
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

            <div class="flex items-center gap-1.5 flex-wrap">
              {#if hit.file_path}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="fts-action-file"
                  onclick={() => void openHitFileDiff(hit)}
                >
                  <FileCode size={11} />
                  <span>Open diff</span>
                </button>
              {/if}
              {#if checkpointId}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="fts-action-checkpoint"
                  onclick={() => void openHitCheckpointDiff(hit)}
                >
                  <GitCompare size={11} />
                  <span>Checkpoint diff</span>
                </button>
              {/if}
              {#if hit.session_id}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="fts-action-transcript"
                  onclick={() => void openHitTranscript(hit)}
                >
                  <Terminal size={11} />
                  <span>Inspect transcript</span>
                </button>
              {/if}
            </div>
          </li>
        {/each}
      </ul>
    {/if}

    {#if activeCheckpoint}
      <div class="gp-card p-3 flex flex-col gap-2" data-testid="fts-checkpoint-drawer">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2 text-xs font-mono text-textPrimary">
            <GitCompare size={13} />
            <span>Checkpoint {activeCheckpoint.checkpointId}</span>
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-label="Close checkpoint diff"
            onclick={() => (activeCheckpoint = null)}
          >
            <X size={12} />
            <span>Close</span>
          </button>
        </div>
        {#if activeCheckpoint.loading}
          <p class="text-meta text-textMuted">Loading checkpoint diff…</p>
        {:else if activeCheckpoint.error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">
            {activeCheckpoint.error}
          </div>
        {:else if activeCheckpoint.diff}
          {#if activeCheckpoint.diff.truncated}
            <div class="gp-notice text-meta" data-tone="warn">
              Checkpoint patch was truncated at its byte bound.
            </div>
          {/if}
          <UnifiedPatchView
            patch={activeCheckpoint.diff.patch}
            emptyMessage="No diff lines in this turn checkpoint."
          />
        {/if}
      </div>
    {/if}

    {#if activeTranscript}
      <div class="gp-card p-3 flex flex-col gap-2" data-testid="fts-transcript-drawer">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2 text-xs font-mono text-textPrimary">
            <Terminal size={13} />
            <span>Session {activeTranscript.hit.session_id}</span>
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-label="Close session transcript"
            onclick={() => (activeTranscript = null)}
          >
            <X size={12} />
            <span>Close</span>
          </button>
        </div>
        {#if activeTranscript.loading}
          <p class="text-meta text-textMuted">Loading saved terminal transcript…</p>
        {:else if activeTranscript.result?.kind === "found"}
          {@const notices = transcriptNotices(activeTranscript.result)}
          {#each notices as notice (notice)}
            <div class="gp-notice text-meta" data-tone="warn">{notice}</div>
          {/each}
          <pre
            class="text-micro font-mono text-textPrimary bg-background/60 rounded p-2.5 max-h-72 overflow-auto whitespace-pre-wrap break-words"
            data-testid="fts-transcript-body"
          >{transcriptPlainText(activeTranscript.result.text) || "(empty transcript)"}</pre>
        {:else if activeTranscript.result?.kind === "missing"}
          <p class="text-meta text-textMuted">
            No saved terminal transcript is available for session {activeTranscript.hit.session_id}.
          </p>
        {:else if activeTranscript.result}
          <div class="gp-notice text-meta" data-tone="warn">
            {activeTranscript.result.reason}
          </div>
        {/if}
      </div>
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
          data-variant={livePolling ? "primary" : undefined}
          aria-pressed={livePolling}
          onclick={() => {
            livePolling = !livePolling;
            if (livePolling) void refreshInspector();
          }}
          data-testid="mcp-inspector-live-toggle"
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
            <span class="gp-chip" data-tone="neutral" data-testid="mcp-inspector-avg-latency">avg {stats.avg_latency_ms}ms</span>
            <span class="gp-chip" data-tone="neutral" data-testid="mcp-inspector-p95-latency">p95 {stats.p95_latency_ms}ms</span>
          {/if}
        </div>
      {/if}
    </div>

    {#if stats && toolEntries.length > 0}
      <div class="flex flex-col gap-2">
        <div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-expanded={showToolMetrics}
            onclick={() => (showToolMetrics = !showToolMetrics)}
            data-testid="mcp-inspector-tools-toggle"
          >
            {#if showToolMetrics}
              <ChevronDown size={11} />
            {:else}
              <ChevronRight size={11} />
            {/if}
            <span>Per-tool metrics ({toolEntries.length})</span>
          </button>
        </div>
        {#if showToolMetrics}
          <div class="gp-card p-2.5 bg-background/40 overflow-x-auto" data-testid="mcp-inspector-by-tool">
            <table class="w-full text-meta border-collapse">
              <thead>
                <tr class="text-left text-micro text-textMuted">
                  <th class="py-1 pr-3">Tool</th>
                  <th class="py-1 pr-3">Calls</th>
                  <th class="py-1 pr-3">Errors</th>
                  <th class="py-1 pr-3">Avg</th>
                  <th class="py-1 pr-3">Max</th>
                  <th class="py-1">Payload</th>
                </tr>
              </thead>
              <tbody>
                {#each toolEntries as [toolName, toolStats] (toolName)}
                  <tr>
                    <td class="py-1 pr-3 font-mono text-xs text-textPrimary">{toolName}</td>
                    <td class="py-1 pr-3 font-mono text-micro">{toolStats.calls}</td>
                    <td class="py-1 pr-3 font-mono text-micro">{toolStats.errors}</td>
                    <td class="py-1 pr-3 font-mono text-micro">{toolStats.avg_latency_ms}ms</td>
                    <td class="py-1 pr-3 font-mono text-micro">{toolStats.max_latency_ms}ms</td>
                    <td class="py-1 font-mono text-micro">{formatPayloadBytes(toolStats.total_payload_bytes)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
      </div>
    {/if}

    {#if mcpError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{mcpError}</div>
    {:else if snapshot && snapshot.entries.length === 0}
      <p class="text-meta text-textMuted">No recent MCP tool calls recorded yet.</p>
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
              {@const expandable = hasExpandableError(entry)}
              {@const isExpanded = expandable && expandedSeq === entry.seq}
              <tr
                class="hover:bg-surfaceHover/40 {expandable ? 'cursor-pointer' : ''}"
                data-testid="mcp-inspector-row"
                onclick={() => toggleErrorRow(entry)}
              >
                <td class="py-1.5 pr-3 font-mono text-micro text-textMuted">#{entry.seq}</td>
                <td class="py-1.5 pr-3 font-mono text-xs text-textPrimary">{entry.tool_name}</td>
                <td class="py-1.5 pr-3 font-mono text-micro">{entry.latency_ms}ms</td>
                <td class="py-1.5 pr-3 font-mono text-micro">{formatPayloadBytes(entry.payload_bytes)}</td>
                <td class="py-1.5 pr-3">
                  <div class="flex flex-wrap gap-1 items-center">
                    {#if expandable}
                      <button
                        type="button"
                        class="gp-chip inline-flex items-center gap-1"
                        data-tone="danger"
                        aria-expanded={isExpanded}
                        onclick={(event) => {
                          event.stopPropagation();
                          toggleErrorRow(entry);
                        }}
                      >
                        {#if isExpanded}
                          <ChevronDown size={10} />
                        {:else}
                          <ChevronRight size={10} />
                        {/if}
                        <span>error</span>
                      </button>
                    {:else}
                      <span class="gp-chip" data-tone={entry.ok ? "ok" : "danger"}>{entry.ok ? "ok" : "error"}</span>
                    {/if}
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
              {#if isExpanded && entry.error}
                <tr class="bg-background/40" data-testid="mcp-inspector-error-detail">
                  <td colspan="6" class="py-2 px-3">
                    <pre class="font-mono text-micro text-textPrimary whitespace-pre-wrap break-words m-0">{entry.error}</pre>
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</section>
