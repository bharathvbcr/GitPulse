<script lang="ts">
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    ArrowLeft,
    FileCode,
    GitBranch,
    MessageSquare,
    RefreshCw,
    Terminal,
  } from "@lucide/svelte";
  import {
    getSessionReplayTimeline,
    type CorrelatedRef,
    type PartialDataBanner,
    type SessionReplayEvent,
    type SessionReplaySource,
    type SessionReplayTimelinePage,
  } from "../../insights/searchInspector";
  import {
    nonStandardRefInventory,
    type NonStandardRefInventory,
  } from "../../ops/model";
  import {
    readSavedTranscript,
    transcriptNotices,
    transcriptPlainText,
    type SavedTranscript,
  } from "../../terminal/savedTranscript";
  import { formatError } from "../../ui/formatError";

  const ALL_REF_NAMESPACES = [
    "refs/backup",
    "refs/codex",
    "refs/gitpulse",
    "refs/integration",
    "refs/rewrite",
  ] as const;

  const SOURCE_FILTERS: { id: SessionReplaySource; label: string }[] = [
    { id: "turn", label: "Turns" },
    { id: "ledger", label: "Ledger" },
    { id: "terminal", label: "Terminal" },
    { id: "git_ref", label: "Git Refs" },
    { id: "mcp", label: "MCP" },
  ];

  let {
    repoPath,
    sessionId,
    onBack,
  }: {
    repoPath: string;
    sessionId: string;
    onBack: () => void;
  } = $props();

  let loading = $state(false);
  let loadingMore = $state(false);
  let error = $state<string | null>(null);
  let page = $state<SessionReplayTimelinePage | null>(null);
  let events = $state<SessionReplayEvent[]>([]);
  let nextCursor = $state<string | null>(null);

  let selectedSource = $state<SessionReplaySource | "all">("all");
  let mcpFlagFilter = $state<"deadline_expired" | "walk_incomplete" | "error" | null>(null);

  // Right-hand artifact inspector state
  let inspectorTab = $state<"terminal" | "refs">("terminal");
  let activeTerminalId = $state<string | null>(null);
  let terminalLoading = $state(false);
  let terminalTranscript = $state<SavedTranscript | null>(null);

  let refInventoryLoading = $state(false);
  let refInventoryError = $state<string | null>(null);
  let refInventory = $state<NonStandardRefInventory | null>(null);

  const banners = $derived<PartialDataBanner[]>(page?.banners ?? []);
  const linkedRefs = $derived<CorrelatedRef[]>(page?.linked_refs ?? []);

  onMount(() => {
    void loadTimeline(true);
    void loadRefInventory();
  });

  $effect(() => {
    void repoPath;
    void sessionId;
    void loadTimeline(true);
    void loadRefInventory();
  });

  async function loadTimeline(reset: boolean) {
    if (!repoPath || !sessionId) return;
    if (reset) {
      loading = true;
      error = null;
    } else {
      loadingMore = true;
    }
    try {
      const result = await getSessionReplayTimeline({
        repoPath,
        sessionId,
        cursor: reset ? null : nextCursor,
        limit: 60,
        sources: selectedSource === "all" ? undefined : [selectedSource],
        mcpFlagFilter,
      });
      page = result;
      events = reset ? result.events : [...events, ...result.events];
      nextCursor = result.next_cursor;
      if (reset && result.terminal_session_id && !activeTerminalId) {
        activeTerminalId = result.terminal_session_id;
        void loadTerminalLog(result.terminal_session_id, result.run_id);
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
      loadingMore = false;
    }
  }

  async function loadTerminalLog(terminalId: string, runId: string | null) {
    activeTerminalId = terminalId;
    inspectorTab = "terminal";
    terminalLoading = true;
    try {
      // Strictly enforce host secret redaction (redact: true) before rendering.
      terminalTranscript = await readSavedTranscript(terminalId, {
        redact: true,
        runId: runId ?? undefined,
      });
    } finally {
      terminalLoading = false;
    }
  }

  async function loadRefInventory() {
    if (!repoPath) return;
    refInventoryLoading = true;
    refInventoryError = null;
    try {
      refInventory = await nonStandardRefInventory(repoPath);
    } catch (err) {
      refInventoryError = formatError(err);
    } finally {
      refInventoryLoading = false;
    }
  }

  function handleSelectEvent(ev: SessionReplayEvent) {
    if (ev.source === "terminal" || ev.terminal_session_id) {
      const tid = ev.terminal_session_id ?? page?.terminal_session_id;
      if (tid) {
        void loadTerminalLog(tid, ev.run_id ?? page?.run_id ?? null);
        return;
      }
    }
    if (ev.source === "git_ref" || ev.ref_name) {
      inspectorTab = "refs";
    }
  }

  function setSourceFilter(next: SessionReplaySource | "all") {
    selectedSource = next;
    void loadTimeline(true);
  }

  function toggleMcpFlag(flag: "deadline_expired" | "walk_incomplete" | "error") {
    mcpFlagFilter = mcpFlagFilter === flag ? null : flag;
    void loadTimeline(true);
  }

  function sourceTone(source: string): string {
    switch (source) {
      case "turn":
        return "accent";
      case "terminal":
        return "ok";
      case "git_ref":
        return "warn";
      case "mcp":
        return "neutral";
      default:
        return "neutral";
    }
  }
</script>

<div class="flex flex-col gap-3" data-testid="session-replay-panel">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2 min-w-0">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={onBack}
        data-testid="replay-back-btn"
      >
        <ArrowLeft size={12} />
        <span>Back to Search</span>
      </button>
      <span class="font-mono text-xs text-textPrimary truncate" data-testid="replay-session-id">
        {sessionId}
      </span>
      {#if page?.run_id}
        <span class="gp-chip font-mono" data-tone="accent">run: {page.run_id}</span>
      {/if}
      {#if page?.terminal_status && page.terminal_status !== "unknown"}
        <span
          class="gp-chip"
          data-tone={page.terminal_status === "present" ? "ok" : "warn"}
        >
          terminal: {page.terminal_status}
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading}
      onclick={() => {
        void loadTimeline(true);
        void loadRefInventory();
      }}
      data-testid="replay-refresh-btn"
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </div>

  {#if banners.length > 0}
    <div class="flex flex-col gap-1.5" data-testid="replay-partial-banners">
      {#each banners as banner (banner.code)}
        <div
          class="gp-notice text-meta flex items-center gap-2"
          data-tone={banner.severity === "warn" ? "warn" : "info"}
          data-testid="replay-partial-banner"
          role="status"
        >
          <AlertTriangle size={13} class="shrink-0" />
          <span>{banner.message}</span>
        </div>
      {/each}
    </div>
  {/if}

  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-1.5 flex-wrap" role="group" aria-label="Filter replay sources">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        aria-pressed={selectedSource === "all"}
        data-variant={selectedSource === "all" ? "primary" : undefined}
        onclick={() => setSourceFilter("all")}
        data-testid="replay-filter-all"
      >
        All
      </button>
      {#each SOURCE_FILTERS as filter (filter.id)}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          aria-pressed={selectedSource === filter.id}
          data-variant={selectedSource === filter.id ? "primary" : undefined}
          onclick={() => setSourceFilter(filter.id)}
          data-testid={`replay-filter-${filter.id}`}
        >
          {filter.label}
        </button>
      {/each}
    </div>

    <div class="flex items-center gap-1.5 flex-wrap" role="group" aria-label="Filter MCP diagnostic flags">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        aria-pressed={mcpFlagFilter === "deadline_expired"}
        data-variant={mcpFlagFilter === "deadline_expired" ? "primary" : undefined}
        onclick={() => toggleMcpFlag("deadline_expired")}
        data-testid="replay-filter-deadline-expired"
      >
        Deadline expired
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        aria-pressed={mcpFlagFilter === "walk_incomplete"}
        data-variant={mcpFlagFilter === "walk_incomplete" ? "primary" : undefined}
        onclick={() => toggleMcpFlag("walk_incomplete")}
        data-testid="replay-filter-walk-incomplete"
      >
        Walk incomplete
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
  {:else}
    <div class="grid grid-cols-1 lg:grid-cols-5 gap-3">
      <!-- Left: Chronological correlated timeline -->
      <div class="lg:col-span-3 flex flex-col gap-2 min-w-0">
        {#if loading && events.length === 0}
          <p class="text-meta text-textMuted">Loading correlated session timeline…</p>
        {:else if events.length === 0}
          <p class="text-meta text-textMuted" data-testid="replay-empty">
            No correlated events match the current filters for this session.
          </p>
        {:else}
          <ul
            class="flex flex-col gap-1.5 max-h-96 overflow-y-auto pr-1"
            data-testid="replay-timeline-list"
          >
            {#each events as ev (ev.event_id)}
              <li>
                <button
                  type="button"
                  class="w-full text-left gp-card p-2.5 bg-background/40 hover:bg-surfaceHover/40 flex flex-col gap-1 transition-colors"
                  onclick={() => handleSelectEvent(ev)}
                  data-testid="replay-event-row"
                >
                  <div class="flex items-center justify-between gap-2 text-micro">
                    <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
                      <span class="gp-chip" data-tone={sourceTone(ev.source)}>{ev.source}</span>
                      {#if ev.role}
                        <span class="gp-chip" data-tone="neutral">
                          <MessageSquare size={9} />
                          {ev.role}
                        </span>
                      {/if}
                      <span class="font-medium text-textPrimary truncate">{ev.title}</span>
                      {#if ev.outcome && ev.outcome !== "ok"}
                        <span
                          class="gp-chip"
                          data-tone={ev.outcome === "failed" ? "danger" : "warn"}
                        >
                          {ev.outcome}
                        </span>
                      {/if}
                      {#if ev.deadline_expired}
                        <span class="gp-chip" data-tone="warn">Deadline expired</span>
                      {/if}
                      {#if ev.walk_incomplete}
                        <span class="gp-chip" data-tone="warn">Walk incomplete</span>
                      {/if}
                      {#if ev.truncated}
                        <span class="gp-chip" data-tone="warn">truncated</span>
                      {/if}
                    </div>
                    <span class="font-mono text-textMuted shrink-0">
                      {#if ev.latency_ms !== null}
                        {ev.latency_ms}ms ·
                      {/if}
                      {ev.timestamp}
                    </span>
                  </div>
                  <p class="text-xs text-textPrimary leading-relaxed break-words">
                    {ev.summary}
                  </p>
                  {#if ev.file_path || ev.ref_name || ev.terminal_session_id}
                    <div class="flex items-center gap-2 text-micro text-textMuted font-mono flex-wrap">
                      {#if ev.file_path}
                        <span class="inline-flex items-center gap-1 truncate">
                          <FileCode size={10} />
                          {ev.file_path}
                        </span>
                      {/if}
                      {#if ev.ref_name}
                        <span class="inline-flex items-center gap-1 truncate">
                          <GitBranch size={10} />
                          {ev.ref_name}
                        </span>
                      {/if}
                      {#if ev.terminal_session_id}
                        <span class="inline-flex items-center gap-1 truncate">
                          <Terminal size={10} />
                          {ev.terminal_session_id}
                        </span>
                      {/if}
                    </div>
                  {/if}
                </button>
              </li>
            {/each}
          </ul>

          <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
            <span>
              Showing {events.length} of {page?.total_estimated ?? events.length} correlated events
            </span>
            {#if nextCursor}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={loadingMore}
                onclick={() => void loadTimeline(false)}
                data-testid="replay-load-more"
              >
                {loadingMore ? "Loading…" : "Load more"}
              </button>
            {/if}
          </div>
        {/if}
      </div>

      <!-- Right: Artifact Inspector (v5 Terminal Log + All 5 Ref Namespaces) -->
      <aside
        class="lg:col-span-2 gp-card p-3 bg-background/40 flex flex-col gap-2.5 min-w-0"
        aria-label="Session Artifact Inspector"
        data-testid="replay-artifact-inspector"
      >
        <div class="gp-segmented" role="group" aria-label="Artifact inspector view">
          <button
            type="button"
            class="gp-seg-btn inline-flex items-center gap-1"
            aria-pressed={inspectorTab === "terminal"}
            data-active={inspectorTab === "terminal"}
            onclick={() => (inspectorTab = "terminal")}
            data-testid="inspector-tab-terminal"
          >
            <Terminal size={11} />
            <span>v5 Terminal Log</span>
          </button>
          <button
            type="button"
            class="gp-seg-btn inline-flex items-center gap-1"
            aria-pressed={inspectorTab === "refs"}
            data-active={inspectorTab === "refs"}
            onclick={() => (inspectorTab = "refs")}
            data-testid="inspector-tab-refs"
          >
            <GitBranch size={11} />
            <span>Refs (5 Namespaces)</span>
          </button>
        </div>

        {#if inspectorTab === "terminal"}
          <div class="flex flex-col gap-2 min-w-0" data-testid="terminal-artifact-inspector">
            {#if activeTerminalId}
              <div class="flex items-center justify-between gap-2 text-micro">
                <span class="font-mono text-textPrimary truncate">{activeTerminalId}</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={terminalLoading}
                  onclick={() => void loadTerminalLog(activeTerminalId!, page?.run_id ?? null)}
                >
                  Refresh
                </button>
              </div>
              {#if terminalLoading}
                <p class="text-meta text-textMuted">Reading redacted v5 terminal transcript…</p>
              {:else if terminalTranscript?.kind === "found"}
                {#each transcriptNotices(terminalTranscript) as notice, idx (`${idx}`)}
                  <div
                    class="gp-notice text-micro"
                    data-tone={terminalTranscript.recordingError || terminalTranscript.gapMarkers > 0 ? "warn" : "info"}
                    data-testid="terminal-transcript-notice"
                  >
                    {notice}
                  </div>
                {/each}
                <pre
                  class="text-micro font-mono bg-surface/60 p-2 rounded max-h-72 overflow-auto whitespace-pre-wrap break-words text-textPrimary"
                  data-testid="terminal-transcript-output"
                >{transcriptPlainText(terminalTranscript.text)}</pre>
              {:else if terminalTranscript?.kind === "missing"}
                <div class="gp-notice text-meta" data-tone="warn" data-testid="terminal-transcript-notice">
                  No saved v5 terminal transcript exists for this session (evicted or aged out past 14 days).
                </div>
              {:else if terminalTranscript}
                <div class="gp-notice text-meta" data-tone="warn" data-testid="terminal-transcript-notice">
                  Terminal transcript {terminalTranscript.kind}: {terminalTranscript.reason}
                </div>
              {/if}
            {:else}
              <p class="text-meta text-textMuted">
                Select a terminal event in the timeline to inspect its redacted v5 terminal log.
              </p>
            {/if}
          </div>
        {:else}
          <div class="flex flex-col gap-2 min-w-0 max-h-80 overflow-y-auto" data-testid="refs-artifact-inspector">
            {#if linkedRefs.length > 0}
              <div class="flex flex-col gap-1">
                <span class="text-micro font-medium text-textPrimary">
                  Correlated with this session ({linkedRefs.length})
                </span>
                {#each linkedRefs as cref (cref.refname)}
                  <div class="text-micro font-mono text-textPrimary flex items-center justify-between gap-2">
                    <span class="truncate">{cref.refname}</span>
                    <span class="gp-chip shrink-0" data-tone="accent">{cref.matched_by}</span>
                  </div>
                {/each}
              </div>
            {/if}

            {#if refInventoryLoading}
              <p class="text-meta text-textMuted">Scanning all five non-standard ref namespaces…</p>
            {:else if refInventoryError}
              <div class="gp-notice text-meta" data-tone="danger">{refInventoryError}</div>
            {:else}
              {#each ALL_REF_NAMESPACES as nsName (nsName)}
                {@const ns = refInventory?.namespaces.find((item) => item.namespace === nsName)}
                <div class="flex flex-col gap-1 p-2 rounded bg-surface/40" data-testid={`ref-ns-${nsName}`}>
                  <div class="flex items-center justify-between gap-2 text-micro">
                    <span class="font-mono text-textPrimary">{nsName}/*</span>
                    <span class="gp-chip" data-tone={(ns?.count ?? 0) > 0 ? "accent" : "neutral"}>
                      {ns?.count ?? 0}
                    </span>
                  </div>
                  {#if ns && ns.samples.length > 0}
                    <ul class="flex flex-col gap-0.5 pl-2">
                      {#each ns.samples as sample (sample.refname)}
                        <li class="text-micro font-mono text-textMuted truncate" title={sample.refname}>
                          {sample.refname}
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>
              {/each}
            {/if}
          </div>
        {/if}
      </aside>
    </div>
  {/if}
</div>
