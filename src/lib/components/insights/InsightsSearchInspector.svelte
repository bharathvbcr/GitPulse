<script lang="ts">
  import { onMount } from "svelte";
  import {
    Activity,
    Code2,
    FileCode,
    FolderGit2,
    GitCompare,
    History,
    RefreshCw,
    Search,
    Terminal,
  } from "@lucide/svelte";
  import {
    checkpointIdFromHit,
    formatPayloadBytes,
    formatSyncFreshness,
    getMcpInspectorRecent,
    parseHighlightedSnippet,
    repoDisplayName,
    searchTranscriptFts,
    SOURCE_KIND_FILTERS,
    sourceKindLabel,
    type McpInspectorSnapshot,
    type TranscriptFtsHit,
    type TranscriptFtsSearchResponse,
  } from "../../insights/searchInspector";
  import { diffTurnCheckpoint, type TurnCheckpointDiff } from "../../diff/turnCheckpoints";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let { initialTab = "fts" }: { initialTab?: "fts" | "mcp" } = $props();

  let tabOverride = $state<"fts" | "mcp" | null>(null);
  const tab = $derived(tabOverride ?? initialTab);

  // Workspace FTS5 provenance search state
  let query = $state("");
  let repoScope = $state<"all" | "current" | string>("all");
  let sourceKindFilter = $state<string>("");
  let ftsLoading = $state(false);
  let ftsError = $state<string | null>(null);
  let response = $state<TranscriptFtsSearchResponse | null>(null);
  let hits = $state<TranscriptFtsHit[]>([]);
  let selectedDocId = $state<string | null>(null);
  let hasSearched = $state(false);

  // Inline checkpoint diff preview state
  let checkpointDiff = $state<TurnCheckpointDiff | null>(null);
  let checkpointDiffLoading = $state(false);
  let checkpointDiffError = $state<string | null>(null);

  // MCP inspector state
  let toolFilter = $state("");
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let snapshot = $state<McpInspectorSnapshot | null>(null);

  const selectedHit = $derived(
    hits.find((h) => h.doc_id === selectedDocId) ?? hits[0] ?? null,
  );

  const selectedPrimaryFile = $derived(
    selectedHit?.file_path ?? selectedHit?.touched_files?.[0] ?? null,
  );

  const selectedCheckpointId = $derived(
    selectedHit ? checkpointIdFromHit(selectedHit) : null,
  );

  const indexedRepos = $derived(response?.indexed_repos ?? []);

  $effect(() => {
    void initialTab;
    tabOverride = null;
  });

  // Load workspace index freshness watermark on mount (read-only, zero sync wait).
  onMount(() => {
    if (tab === "mcp") {
      void refreshInspector();
    } else {
      void loadIndexStatus();
    }
  });

  // Lazily fetch inline checkpoint diff when a turn_checkpoint hit is selected.
  $effect(() => {
    const hit = selectedHit;
    const cpId = selectedCheckpointId;
    checkpointDiff = null;
    checkpointDiffError = null;
    checkpointDiffLoading = false;
    if (!hit || !cpId || !hit.repo_anchor) return;
    let cancelled = false;
    checkpointDiffLoading = true;
    void diffTurnCheckpoint(hit.repo_anchor, cpId)
      .then((diff) => {
        if (!cancelled) checkpointDiff = diff;
      })
      .catch((err) => {
        if (!cancelled) checkpointDiffError = formatError(err);
      })
      .finally(() => {
        if (!cancelled) checkpointDiffLoading = false;
      });
    return () => {
      cancelled = true;
    };
  });

  async function loadIndexStatus() {
    try {
      const res = await searchTranscriptFts({
        repoPath: $currentRepoPath,
        query: "",
        limit: 1,
      });
      response = res;
    } catch {
      // Non-fatal: status indicator degrades gracefully until first search.
    }
  }

  function resolveSelectedRepoAnchor(): string | null {
    if (repoScope === "all") return null;
    if (repoScope === "current") return $currentRepoPath;
    return repoScope;
  }

  async function runFtsSearch() {
    if (!query.trim()) return;
    ftsLoading = true;
    ftsError = null;
    try {
      const res = await searchTranscriptFts({
        repoPath: $currentRepoPath,
        repoAnchor: resolveSelectedRepoAnchor(),
        sourceKind: sourceKindFilter || null,
        query: query.trim(),
        limit: 40,
      });
      response = res;
      hits = res.hits;
      selectedDocId = res.hits[0]?.doc_id ?? null;
      hasSearched = true;
    } catch (err) {
      ftsError = formatError(err);
    } finally {
      ftsLoading = false;
    }
  }

  function handleFtsSearch(event: SubmitEvent) {
    event.preventDefault();
    void runFtsSearch();
  }

  function selectSourceKind(kind: string) {
    sourceKindFilter = kind;
    if (query.trim()) {
      void runFtsSearch();
    }
  }

  function handleScopeChange(event: Event) {
    const target = event.currentTarget as HTMLSelectElement;
    repoScope = target.value;
    if (query.trim()) {
      void runFtsSearch();
    }
  }

  async function ensureRepoOpen(targetRepo: string, afterOpen: () => void) {
    const current = $currentRepoPath;
    if (targetRepo && current !== targetRepo) {
      await repoStore.openRepo(targetRepo, {
        onReady: () => {
          afterOpen();
        },
      });
      return;
    }
    afterOpen();
  }

  function openFileDiff(hit: TranscriptFtsHit, filePath: string) {
    void ensureRepoOpen(hit.repo_anchor, () => {
      void repoStore.selectFileDiff(filePath, false);
    });
  }

  function openInCode(hit: TranscriptFtsHit, filePath: string) {
    void ensureRepoOpen(hit.repo_anchor, () => {
      repoStore.selectFilePath(filePath);
      repoStore.setActiveTab("code", "explorer");
    });
  }

  function openSession(hit: TranscriptFtsHit) {
    void ensureRepoOpen(hit.repo_anchor, () => {
      repoStore.setTerminalOpen(true);
      if (typeof window !== "undefined") {
        window.dispatchEvent(
          new CustomEvent("waylode:open-session", {
            detail: { repoPath: hit.repo_anchor, sessionId: hit.session_id },
          }),
        );
      }
    });
  }

  function openCheckpoint(hit: TranscriptFtsHit) {
    void ensureRepoOpen(hit.repo_anchor, () => {
      repoStore.setActiveTab("history", "diff");
      const firstFile = hit.file_path ?? hit.touched_files?.[0];
      if (firstFile) {
        void repoStore.selectFileDiff(firstFile, false);
      }
    });
  }

  async function refreshInspector() {
    mcpLoading = true;
    mcpError = null;
    try {
      snapshot = await getMcpInspectorRecent(toolFilter || null, 100);
    } catch (err) {
      mcpError = formatError(err);
    } finally {
      mcpLoading = false;
    }
  }
</script>

<section
  class="gp-card p-4 flex flex-col gap-3"
  data-testid="insights-search-inspector"
  aria-label="Provenance Search and MCP Call Inspector"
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
        <span>Provenance Search</span>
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

    {#if tab === "fts" && response}
      <div class="flex items-center gap-1.5 text-micro text-textMuted" data-testid="fts-sync-status">
        <span class="gp-chip" data-tone={response.indexing ? "warn" : "ok"}>
          {formatSyncFreshness(response)}
        </span>
      </div>
    {/if}
  </header>

  {#if tab === "fts"}
    <form class="flex items-center gap-2 flex-wrap" onsubmit={handleFtsSearch}>
      <input
        type="search"
        class="gp-field flex-1 min-w-56"
        placeholder='Search workspace… e.g. file:auth.rs "retry loop" OR migration'
        bind:value={query}
        aria-label="Search workspace transcripts, ledger, and checkpoints"
        data-testid="fts-search-input"
      />
      <select
        class="gp-select w-52"
        value={repoScope}
        onchange={handleScopeChange}
        aria-label="Repository scope"
        data-testid="fts-repo-scope"
      >
        <option value="all">All workspace repositories</option>
        {#if $currentRepoPath}
          <option value="current">Current repository ({repoDisplayName($currentRepoPath)})</option>
        {/if}
        {#each indexedRepos as anchor (anchor)}
          <option value={anchor}>{repoDisplayName(anchor)}</option>
        {/each}
      </select>
      <button
        type="submit"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={ftsLoading || !query.trim()}
        data-testid="fts-search-btn"
      >
        <Search size={11} />
        <span>{ftsLoading ? "Searching…" : "Search"}</span>
      </button>
    </form>

    <div class="flex items-center gap-1.5 flex-wrap" role="group" aria-label="Filter by source kind" data-testid="fts-kind-filters">
      {#each SOURCE_KIND_FILTERS as filter (filter.id)}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={sourceKindFilter === filter.id ? "primary" : undefined}
          aria-pressed={sourceKindFilter === filter.id}
          data-testid={`fts-kind-${filter.id || "all"}`}
          onclick={() => selectSourceKind(filter.id)}
        >
          {filter.label}
        </button>
      {/each}
    </div>

    {#if ftsError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{ftsError}</div>
    {:else if hasSearched && hits.length === 0}
      <p class="text-meta text-textMuted" data-testid="fts-empty">
        No matching transcripts, terminal logs, ledger events, or turn checkpoints.
      </p>
    {:else if hits.length > 0}
      <div class="grid grid-cols-1 lg:grid-cols-12 gap-3 min-h-0" data-testid="fts-split-pane">
        <!-- Left pane: unified BM25 results list -->
        <ul
          class="lg:col-span-5 flex flex-col gap-2 max-h-96 overflow-y-auto pr-1"
          role="listbox"
          aria-label="Provenance search results"
          data-testid="fts-results"
        >
          {#each hits as hit (`${hit.doc_id}:${hit.session_id}`)}
            {@const isSelected = selectedHit?.doc_id === hit.doc_id}
            <li data-testid="fts-hit-row">
              <button
                type="button"
                role="option"
                aria-selected={isSelected}
                class="w-full text-left gp-card p-2.5 flex flex-col gap-1.5 transition-colors {isSelected
                  ? 'bg-accent/15 border border-accent/65'
                  : 'bg-background/40 hover:bg-surfaceHover/40'}"
                onclick={() => (selectedDocId = hit.doc_id)}
                data-testid="fts-hit-select"
              >
                <div class="flex items-center justify-between gap-2 text-micro">
                  <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
                    <span
                      class="gp-chip inline-flex items-center gap-1"
                      data-tone="neutral"
                      title={hit.repo_anchor}
                      data-testid="fts-repo-badge"
                    >
                      <FolderGit2 size={10} />
                      <span>{repoDisplayName(hit.repo_anchor)}</span>
                    </span>
                    <span class="gp-chip" data-tone="accent">{sourceKindLabel(hit.source_kind)}</span>
                  </div>
                  <span class="font-mono text-textMuted shrink-0">BM25 {hit.score.toFixed(2)}</span>
                </div>

                <div class="flex items-center gap-2 text-micro text-textMuted min-w-0">
                  <span class="font-mono text-textPrimary truncate">{hit.session_id}</span>
                  {#if hit.file_path}
                    <span class="inline-flex items-center gap-1 font-mono truncate">
                      <FileCode size={10} />
                      <span>{hit.file_path}</span>
                    </span>
                  {/if}
                  {#if hit.touched_files.length > 1}
                    <span class="gp-chip" data-tone="neutral">+{hit.touched_files.length - 1} files</span>
                  {/if}
                </div>

                <p class="text-xs text-textPrimary leading-relaxed line-clamp-3">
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

        <!-- Right pane: inline provenance preview & one-click navigation -->
        {#if selectedHit}
          <article
            class="lg:col-span-7 gp-card p-3 bg-background/40 flex flex-col gap-3 max-h-96 overflow-y-auto"
            aria-label="Selected provenance preview"
            data-testid="fts-preview-pane"
          >
            <header class="flex items-start justify-between gap-2 flex-wrap">
              <div class="flex flex-col gap-1 min-w-0">
                <div class="flex items-center gap-1.5 flex-wrap">
                  <span class="gp-chip" data-tone="neutral" title={selectedHit.repo_anchor}>
                    <FolderGit2 size={10} />
                    <span>{repoDisplayName(selectedHit.repo_anchor)}</span>
                  </span>
                  <span class="gp-chip" data-tone="accent">{sourceKindLabel(selectedHit.source_kind)}</span>
                  <span class="font-mono text-micro text-textPrimary">{selectedHit.session_id}</span>
                </div>
                <span class="font-mono text-micro text-textMuted">
                  {selectedHit.timestamp} · BM25 {selectedHit.score.toFixed(2)}
                </span>
              </div>

              <div class="flex items-center gap-1.5 flex-wrap">
                {#if selectedPrimaryFile}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="primary"
                    data-testid="fts-open-file-diff"
                    onclick={() => openFileDiff(selectedHit, selectedPrimaryFile)}
                  >
                    <GitCompare size={11} />
                    <span>Open File Diff</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fts-open-code"
                    onclick={() => openInCode(selectedHit, selectedPrimaryFile)}
                  >
                    <Code2 size={11} />
                    <span>Open in Code</span>
                  </button>
                {/if}
                {#if selectedHit.source_kind === "turn_checkpoint"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fts-open-checkpoint"
                    onclick={() => openCheckpoint(selectedHit)}
                  >
                    <History size={11} />
                    <span>Open Checkpoint</span>
                  </button>
                {:else}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fts-open-session"
                    onclick={() => openSession(selectedHit)}
                  >
                    <Terminal size={11} />
                    <span>Open Session</span>
                  </button>
                {/if}
              </div>
            </header>

            {#if selectedHit.touched_files.length > 0}
              <div class="flex flex-col gap-1.5" data-testid="fts-checkpoint-files">
                <span class="text-micro font-medium text-textMuted">
                  Touched files ({selectedHit.touched_files.length})
                </span>
                <ul class="flex flex-col gap-1">
                  {#each selectedHit.touched_files as file (file)}
                    <li class="flex items-center justify-between gap-2 px-2 py-1 rounded bg-surface/50 text-micro">
                      <span class="font-mono text-textPrimary truncate">{file}</span>
                      <div class="flex items-center gap-1 shrink-0">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => openFileDiff(selectedHit, file)}
                        >
                          Diff
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          onclick={() => openInCode(selectedHit, file)}
                        >
                          Code
                        </button>
                      </div>
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}

            {#if selectedHit.source_kind === "turn_checkpoint"}
              <div class="flex flex-col gap-1">
                <span class="text-micro font-medium text-textMuted">Checkpoint Diff Summary</span>
                {#if checkpointDiffLoading}
                  <p class="text-micro text-textMuted">Loading checkpoint diff…</p>
                {:else if checkpointDiff?.patch}
                  <pre class="text-micro font-mono text-textPrimary bg-surface/60 p-2.5 rounded overflow-x-auto max-h-48 whitespace-pre-wrap">{checkpointDiff.patch}</pre>
                {:else}
                  {#if checkpointDiffError}
                    <p class="text-micro text-textMuted">{checkpointDiffError}</p>
                  {/if}
                  <pre class="text-micro font-mono text-textPrimary bg-surface/60 p-2.5 rounded overflow-x-auto whitespace-pre-wrap">{selectedHit.body_excerpt}</pre>
                {/if}
              </div>
            {:else}
              <div class="flex flex-col gap-1">
                <span class="text-micro font-medium text-textMuted">
                  {selectedHit.source_kind === "ledger" ? "Ledger Event Details" : "Transcript Excerpt"}
                </span>
                <pre
                  class="text-micro font-mono text-textPrimary bg-surface/60 p-2.5 rounded overflow-x-auto whitespace-pre-wrap leading-relaxed"
                  data-testid="fts-preview-body"
                >{selectedHit.body_excerpt || selectedHit.snippet}</pre>
              </div>
            {/if}
          </article>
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
