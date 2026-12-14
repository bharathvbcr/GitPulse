<script lang="ts">
  import { onMount } from "svelte";
  import {
    Activity,
    EyeOff,
    FileCode,
    FolderGit2,
    GitCommitHorizontal,
    RefreshCw,
    ScrollText,
    Search,
    Terminal,
  } from "@lucide/svelte";
  import {
    formatPayloadBytes,
    getGlobalSearchPreview,
    getMcpInspectorRecent,
    parseHighlightedSnippet,
    repoDisplayName,
    searchGlobalCatalog,
    setGlobalSearchRepoExcluded,
    type GlobalSearchHit,
    type GlobalSearchPreview,
    type McpInspectorSnapshot,
  } from "../../insights/searchInspector";
  import { LAUNCHERS, type LauncherKind } from "../../terminal/tabs";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let { initialTab = "fts" }: { initialTab?: "fts" | "mcp" } = $props();

  let tabOverride = $state<"fts" | "mcp" | null>(null);
  const tab = $derived(tabOverride ?? initialTab);

  // Global FTS5 workspace search state
  let query = $state("");
  let repoFilter = $state<string>("all");
  let launcherFilter = $state<LauncherKind | "all">("all");
  let ftsLoading = $state(false);
  let ftsError = $state<string | null>(null);
  let hits = $state<GlobalSearchHit[]>([]);
  let indexedRepos = $state<string[]>([]);
  let excludedRepos = $state<string[]>([]);
  let totalDocs = $state<number>(0);
  let hasSearched = $state(false);

  // Split preview pane state
  let selectedDocId = $state<string | null>(null);
  let previewLoading = $state(false);
  let previewError = $state<string | null>(null);
  let preview = $state<GlobalSearchPreview | null>(null);
  let showFullTranscript = $state(false);
  let previewRequestSeq = 0;

  // MCP inspector state
  let toolFilter = $state("");
  let mcpLoading = $state(false);
  let mcpError = $state<string | null>(null);
  let snapshot = $state<McpInspectorSnapshot | null>(null);

  const selectedHit = $derived(hits.find((h) => h.doc_id === selectedDocId) ?? null);

  const availableRepos = $derived.by(() => {
    const set = new Set<string>(indexedRepos);
    if ($currentRepoPath) set.add($currentRepoPath);
    return Array.from(set).sort();
  });

  $effect(() => {
    void initialTab;
    tabOverride = null;
  });

  onMount(() => {
    if (tab === "mcp") void refreshInspector();
  });

  async function runGlobalSearch() {
    if (!query.trim()) return;
    ftsLoading = true;
    ftsError = null;
    try {
      const repoAnchor =
        repoFilter === "all"
          ? null
          : repoFilter === "current"
            ? $currentRepoPath
            : repoFilter;
      const response = await searchGlobalCatalog(query.trim(), {
        repoAnchor,
        launcher: launcherFilter === "all" ? null : launcherFilter,
        activeRepoPath: $currentRepoPath,
        limit: 40,
      });
      hits = response.hits;
      indexedRepos = response.repos;
      excludedRepos = response.excluded_repos;
      totalDocs = response.total_docs;
      hasSearched = true;
      if (response.hits.length > 0) {
        const keep = response.hits.find((h) => h.doc_id === selectedDocId);
        void selectHit(keep ?? response.hits[0]);
      } else {
        selectedDocId = null;
        preview = null;
        previewError = null;
      }
    } catch (err) {
      ftsError = formatError(err);
    } finally {
      ftsLoading = false;
    }
  }

  async function handleFtsSearch(event: SubmitEvent) {
    event.preventDefault();
    await runGlobalSearch();
  }

  function setLauncherChip(kind: LauncherKind | "all") {
    launcherFilter = kind;
    if (query.trim()) {
      void runGlobalSearch();
    }
  }

  function handleRepoFilterChange() {
    if (query.trim()) {
      void runGlobalSearch();
    }
  }

  async function selectHit(hit: GlobalSearchHit) {
    selectedDocId = hit.doc_id;
    showFullTranscript = false;
    previewLoading = true;
    previewError = null;
    const seq = ++previewRequestSeq;
    try {
      const loaded = await getGlobalSearchPreview(hit.doc_id, $currentRepoPath);
      if (seq !== previewRequestSeq) return;
      preview = loaded;
    } catch (err) {
      if (seq !== previewRequestSeq) return;
      previewError = formatError(err);
      preview = null;
    } finally {
      if (seq === previewRequestSeq) {
        previewLoading = false;
      }
    }
  }

  async function ensureRepoOpen(targetRepo: string) {
    if (!targetRepo) return;
    if ($currentRepoPath !== targetRepo) {
      await repoStore.openRepo(targetRepo);
    }
  }

  async function handleJumpToFile() {
    const active = preview ?? selectedHit;
    if (!active?.file_path) return;
    const targetRepo = active.worktree_path || active.repo_anchor;
    await ensureRepoOpen(targetRepo);
    await repoStore.selectFileDiff(active.file_path, false);
  }

  async function handleJumpToCheckpoint() {
    const active = preview ?? selectedHit;
    if (!active) return;
    const targetRepo = active.worktree_path || active.repo_anchor;
    await ensureRepoOpen(targetRepo);
    repoStore.setActiveTab("history", "diff");
  }

  function handleOpenTranscript() {
    showFullTranscript = !showFullTranscript;
  }

  async function handleToggleExcludeRepo(repoAnchor: string, excluded: boolean) {
    try {
      excludedRepos = await setGlobalSearchRepoExcluded(repoAnchor, excluded);
      if (query.trim()) {
        await runGlobalSearch();
      }
    } catch (err) {
      ftsError = formatError(err);
    }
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
  aria-label="Cross-Session Search and MCP Call Inspector"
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
    {#if tab === "fts" && totalDocs > 0}
      <span class="text-micro font-mono text-textMuted" data-testid="fts-catalog-stats">
        {totalDocs.toLocaleString()} indexed docs · {indexedRepos.length} {indexedRepos.length === 1 ? "repository" : "repositories"}
      </span>
    {/if}
  </header>

  {#if tab === "fts"}
    <form class="flex items-center gap-2 flex-wrap" onsubmit={handleFtsSearch}>
      <input
        type="search"
        class="gp-field flex-1 min-w-56"
        placeholder="Search across all trusted repositories, agent turns, and PTY logs…"
        bind:value={query}
        aria-label="Search cross-session transcripts and ledger"
        data-testid="fts-search-input"
      />
      <select
        class="gp-select text-xs max-w-52"
        bind:value={repoFilter}
        onchange={handleRepoFilterChange}
        aria-label="Filter by repository"
        data-testid="fts-repo-filter"
      >
        <option value="all">All trusted repositories</option>
        {#if $currentRepoPath}
          <option value="current">Current: {repoDisplayName($currentRepoPath)}</option>
        {/if}
        {#each availableRepos as repo (repo)}
          {#if repo !== $currentRepoPath}
            <option value={repo}>{repoDisplayName(repo)}</option>
          {/if}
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

    <div
      class="flex items-center gap-1.5 flex-wrap"
      role="group"
      aria-label="Filter by launcher"
      data-testid="fts-launcher-chips"
    >
      <button
        type="button"
        class="gp-chip cursor-pointer"
        data-tone={launcherFilter === "all" ? "accent" : "neutral"}
        aria-pressed={launcherFilter === "all"}
        data-testid="fts-launcher-all"
        onclick={() => setLauncherChip("all")}
      >
        All launchers
      </button>
      {#each LAUNCHERS as item (item.kind)}
        <button
          type="button"
          class="gp-chip cursor-pointer"
          data-tone={launcherFilter === item.kind ? "accent" : "neutral"}
          aria-pressed={launcherFilter === item.kind}
          data-testid={`fts-launcher-${item.kind}`}
          onclick={() => setLauncherChip(item.kind)}
        >
          {item.label}
        </button>
      {/each}
    </div>

    {#if ftsError}
      <div class="gp-notice text-meta" data-tone="danger" role="alert">{ftsError}</div>
    {:else if hasSearched && hits.length === 0}
      <p class="text-meta text-textMuted" data-testid="fts-empty">
        No matching transcripts, PTY logs, ledger events, or turn checkpoints.
      </p>
    {:else if hits.length > 0}
      <div class="grid grid-cols-1 lg:grid-cols-12 gap-3 min-h-72" data-testid="fts-split-pane">
        <!-- Left pane: interactive hit list -->
        <ul
          class="lg:col-span-5 flex flex-col gap-2 max-h-96 overflow-y-auto pr-1"
          role="listbox"
          aria-label="Search results"
          data-testid="fts-results"
        >
          {#each hits as hit (`${hit.doc_id}:${hit.session_id}`)}
            {@const isSelected = selectedDocId === hit.doc_id}
            <li data-testid="fts-hit-row" role="option" aria-selected={isSelected}>
              <button
                type="button"
                class="w-full text-left gp-card p-2.5 flex flex-col gap-1 transition-colors cursor-pointer {isSelected
                  ? 'bg-accent/10 ring-1 ring-accent/50'
                  : 'bg-background/40 hover:bg-surfaceHover/50'}"
                data-selected={isSelected}
                data-testid="fts-hit-button"
                onclick={() => void selectHit(hit)}
              >
                <div class="flex items-center justify-between gap-2 text-micro w-full">
                  <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
                    <span class="gp-chip" data-tone="accent">{hit.launcher}</span>
                    <span class="gp-chip" data-tone="neutral">{hit.source_kind}</span>
                    <span class="inline-flex items-center gap-1 font-mono text-textMuted truncate">
                      <FolderGit2 size={10} />
                      {repoDisplayName(hit.repo_anchor)}
                    </span>
                  </div>
                  <span class="font-mono text-textMuted shrink-0">BM25 {hit.score.toFixed(2)}</span>
                </div>
                <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                  <span class="font-mono text-textPrimary truncate">{hit.session_id}</span>
                  {#if hit.file_path}
                    <span class="inline-flex items-center gap-1 font-mono truncate max-w-44">
                      <FileCode size={10} />
                      {hit.file_path}
                    </span>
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
                <span class="text-micro font-mono text-textMuted">{hit.timestamp}</span>
              </button>
            </li>
          {/each}
        </ul>

        <!-- Right pane: redacted context preview & jump actions -->
        <div
          class="lg:col-span-7 gp-card p-3 bg-background/40 flex flex-col gap-2.5 max-h-96 overflow-y-auto"
          data-testid="fts-preview-pane"
          aria-label="Redacted context preview"
        >
          {#if previewLoading}
            <p class="text-meta text-textMuted" data-testid="fts-preview-loading">
              Loading redacted context…
            </p>
          {:else if previewError}
            <div class="gp-notice text-meta" data-tone="danger" role="alert">{previewError}</div>
          {:else if preview}
            <div class="flex items-start justify-between gap-2 flex-wrap pb-1">
              <div class="flex flex-col gap-1 min-w-0">
                <div class="flex items-center gap-1.5 flex-wrap text-micro">
                  <span class="gp-chip" data-tone="accent">{preview.launcher}</span>
                  <span class="gp-chip" data-tone="neutral">{preview.source_kind}</span>
                  <span class="font-mono text-textPrimary truncate">{preview.session_id}</span>
                </div>
                <div class="flex items-center gap-2 text-micro font-mono text-textMuted flex-wrap">
                  <span title={preview.repo_anchor}>{repoDisplayName(preview.repo_anchor)}</span>
                  {#if preview.worktree_path && preview.worktree_path !== preview.repo_anchor}
                    <span title={preview.worktree_path}>wt: {repoDisplayName(preview.worktree_path)}</span>
                  {/if}
                  <span>{preview.timestamp}</span>
                </div>
              </div>

              <div class="flex items-center gap-1.5 flex-wrap shrink-0">
                {#if preview.file_path}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fts-jump-file"
                    onclick={() => void handleJumpToFile()}
                  >
                    <FileCode size={11} />
                    <span>Jump to file</span>
                  </button>
                {/if}
                {#if preview.checkpoint_ref || preview.source_kind === "turn_checkpoint"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="fts-jump-checkpoint"
                    onclick={() => void handleJumpToCheckpoint()}
                  >
                    <GitCommitHorizontal size={11} />
                    <span>Jump to checkpoint</span>
                  </button>
                {/if}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  aria-pressed={showFullTranscript}
                  data-testid="fts-open-transcript"
                  onclick={handleOpenTranscript}
                >
                  {#if preview.source_kind === "pty"}
                    <Terminal size={11} />
                  {:else}
                    <ScrollText size={11} />
                  {/if}
                  <span>
                    {showFullTranscript
                      ? "Hide session context"
                      : `Open transcript (${preview.surrounding_turns.length})`}
                  </span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  title="Exclude this repository from the global search catalog"
                  data-testid="fts-exclude-repo"
                  onclick={() => void handleToggleExcludeRepo(preview!.repo_anchor, true)}
                >
                  <EyeOff size={11} />
                  <span>Exclude repository</span>
                </button>
              </div>
            </div>

            {#if preview.file_path}
              <div class="text-micro font-mono text-textMuted flex items-center gap-1.5">
                <FileCode size={11} />
                <span class="truncate">{preview.file_path}</span>
              </div>
            {/if}

            {#if showFullTranscript && preview.surrounding_turns.length > 0}
              <div class="flex flex-col gap-2" data-testid="fts-preview-transcript">
                {#each preview.surrounding_turns as turn (turn.doc_id)}
                  <div
                    class="rounded p-2 text-xs font-mono whitespace-pre-wrap break-words leading-relaxed {turn.is_selected
                      ? 'bg-accent/15 ring-1 ring-accent/40 text-textPrimary'
                      : 'bg-surface/40 text-textSecondary'}"
                  >
                    <div class="flex items-center justify-between gap-2 text-micro text-textMuted mb-1">
                      <span>{turn.launcher} · {turn.source_kind}</span>
                      <span>{turn.timestamp}</span>
                    </div>
                    {turn.body}
                  </div>
                {/each}
              </div>
            {:else}
              <pre
                class="text-xs font-mono text-textPrimary whitespace-pre-wrap break-words leading-relaxed bg-surface/30 rounded p-2.5"
                data-testid="fts-preview-body"
              >{preview.body}</pre>
            {/if}
          {:else}
            <p class="text-meta text-textMuted" data-testid="fts-preview-empty">
              Select a search result on the left to inspect its redacted context.
            </p>
          {/if}
        </div>
      </div>
    {/if}

    {#if excludedRepos.length > 0}
      <div class="flex items-center gap-1.5 flex-wrap text-micro text-textMuted" data-testid="fts-excluded-repos">
        <span>Excluded repositories:</span>
        {#each excludedRepos as repo (repo)}
          <button
            type="button"
            class="gp-chip cursor-pointer"
            data-tone="warn"
            title={`Click to re-include ${repo}`}
            onclick={() => void handleToggleExcludeRepo(repo, false)}
          >
            {repoDisplayName(repo)} ×
          </button>
        {/each}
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
