<script lang="ts">
  /**
   * Execution Inspector dock for Mavi:
   * - Context & Usage: live context fill gauge, autocompact threshold marker,
   *   cache hit ratio, token breakdown, and per-turn usage table.
   * - Live Output: virtualized log viewer for tool calls and Bash/command
   *   output with filter, follow-tail, copy, and evicted-buffer notice.
   * - Subagent Tree: hierarchical view of Task/Agent invocations, nested child
   *   tool calls, and retained subagent text/thinking prose blocks.
   */
  import { onDestroy, tick } from "svelte";
  import {
    Activity,
    ArrowDownToLine,
    Ban,
    Bot,
    Brain,
    Check,
    ChevronRight,
    CircleCheck,
    CircleX,
    Copy,
    Cpu,
    GitBranch,
    LoaderCircle,
    MessageSquareText,
    Search,
    Terminal,
    TriangleAlert,
    X,
  } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import {
    autocompactMarkerPct,
    buildSubagentTree,
    contextFillPct,
    formatBytes,
    formatTokens,
    virtualWindow,
    type SubagentTreeNode,
  } from "../../mavi/execGraph";
  import type { ExecNode, MaviExecGraph } from "../../mavi/types";

  export type InspectorTab = "context" | "output" | "subagents";

  const LOG_ROW_HEIGHT = 20;
  const MAX_EXEC_OUTPUT_BYTES = 16 * 1024 * 1024;

  let {
    graph,
    activeTab = $bindable<InspectorTab>("output"),
    selectedNodeId = $bindable<string | null>(null),
    threadTitle = "",
    sharedDrawer = false,
    onHide,
  }: {
    graph: MaviExecGraph | null;
    activeTab?: InspectorTab;
    selectedNodeId?: string | null;
    threadTitle?: string;
    sharedDrawer?: boolean;
    onHide?: () => void;
  } = $props();

  let filterQuery = $state("");
  let followTail = $state(true);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let logScroller: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let viewportHeight = $state(360);
  let collapsedTree = $state<Record<string, boolean>>({});

  onDestroy(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer);
  });

  let nodes = $derived(graph?.nodes ?? []);
  let context = $derived(graph?.context ?? null);
  let fillPct = $derived(contextFillPct(context));
  let compactPct = $derived(autocompactMarkerPct(context));
  let subagentRoots = $derived(buildSubagentTree(nodes));

  let subagentCount = $derived(nodes.filter((n) => n.kind === "subagent").length);
  let activeSubagentCount = $derived(nodes.filter((n) => n.kind === "subagent" && n.status === "running").length);
  let childToolCount = $derived(nodes.filter((n) => n.parent_id !== null).length);

  // Default to the most recently active/added node when none is explicitly selected.
  let effectiveNode = $derived.by<ExecNode | null>(() => {
    if (nodes.length === 0) return null;
    if (selectedNodeId) {
      const found = nodes.find((n) => n.id === selectedNodeId);
      if (found) return found;
    }
    const running = [...nodes].reverse().find((n) => n.status === "running");
    return running ?? nodes[nodes.length - 1] ?? null;
  });

  let rawLines = $derived.by<string[]>(() => {
    const out = effectiveNode?.output ?? "";
    if (!out) return [];
    return out.split("\n");
  });

  let filteredLines = $derived.by<{ lineNo: number; text: string }[]>(() => {
    const q = filterQuery.trim().toLowerCase();
    const out: { lineNo: number; text: string }[] = [];
    for (let i = 0; i < rawLines.length; i += 1) {
      const text = rawLines[i]!;
      if (!q || text.toLowerCase().includes(q)) {
        out.push({ lineNo: i + 1, text });
      }
    }
    return out;
  });

  let windowSlice = $derived(virtualWindow(filteredLines.length, scrollTop, viewportHeight, LOG_ROW_HEIGHT, 10));
  let visibleLines = $derived(filteredLines.slice(windowSlice.start, windowSlice.end));

  // Observe log viewport height for accurate virtualization.
  $effect(() => {
    const el = logScroller;
    if (!el || typeof ResizeObserver === "undefined") return;
    viewportHeight = el.clientHeight || 360;
    const observer = new ResizeObserver(() => {
      if (el) viewportHeight = el.clientHeight || 360;
    });
    observer.observe(el);
    return () => observer.disconnect();
  });

  // Follow tail when new output lines arrive.
  $effect(() => {
    const count = filteredLines.length;
    const nodeKey = effectiveNode?.id ?? "";
    void count;
    void nodeKey;
    if (!followTail || activeTab !== "output" || !logScroller) return;
    void tick().then(() => {
      if (!logScroller || !followTail) return;
      const maxTop = Math.max(0, logScroller.scrollHeight - logScroller.clientHeight);
      logScroller.scrollTop = maxTop;
      scrollTop = maxTop;
    });
  });

  function handleLogScroll() {
    if (!logScroller) return;
    scrollTop = logScroller.scrollTop;
    const distanceFromBottom = logScroller.scrollHeight - logScroller.clientHeight - logScroller.scrollTop;
    if (distanceFromBottom > LOG_ROW_HEIGHT * 2 && followTail) {
      followTail = false;
    }
  }

  function toggleFollowTail() {
    followTail = !followTail;
    if (followTail && logScroller) {
      const maxTop = Math.max(0, logScroller.scrollHeight - logScroller.clientHeight);
      logScroller.scrollTop = maxTop;
      scrollTop = maxTop;
    }
  }

  async function copySelectedOutput() {
    const text = effectiveNode?.output ?? "";
    if (!text) return;
    if (!(await copyText(text))) return;
    copied = true;
    if (copyTimer !== undefined) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copied = false;
      copyTimer = undefined;
    }, 1600);
  }

  function inspectNode(nodeId: string) {
    selectedNodeId = nodeId;
    activeTab = "output";
    followTail = true;
  }

  function toggleTreeNode(id: string) {
    collapsedTree = { ...collapsedTree, [id]: !collapsedTree[id] };
  }

  function formatDuration(node: ExecNode): string {
    if (node.started_at_ms === null) return "";
    const end = node.ended_at_ms ?? Date.now();
    const ms = Math.max(0, end - node.started_at_ms);
    if (ms < 1000) return `${ms}ms`;
    const s = (ms / 1000).toFixed(ms < 10_000 ? 1 : 0);
    return `${s}s`;
  }

  function gaugeTone(pct: number | null): "accent" | "warn" | "danger" {
    if (pct === null) return "accent";
    if (pct >= 90) return "danger";
    if (pct >= 75) return "warn";
    return "accent";
  }

  function statusTone(status: string): string {
    switch (status) {
      case "running":
        return "text-accent";
      case "error":
        return "text-danger";
      case "denied":
      case "interrupted":
        return "text-warn";
      default:
        return "text-ok";
    }
  }
</script>

{#snippet renderTreeNode(entry: SubagentTreeNode, depth: number)}
  {@const node = entry.node}
  {@const hasDetails = entry.children.length > 0 || node.prose.length > 0}
  {@const isCollapsed = !!collapsedTree[node.id]}
  <div class="exec-tree-item" style:padding-left="{depth * 14}px" data-testid="exec-tree-node" data-node-id={node.id}>
    <div class="exec-tree-row flex items-center gap-1.5 rounded px-2 py-1.5 text-xs">
      {#if hasDetails}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-expanded={!isCollapsed}
          aria-label={isCollapsed ? `Expand ${node.name}` : `Collapse ${node.name}`}
          onclick={() => toggleTreeNode(node.id)}
        >
          <ChevronRight size={11} class="exec-chevron {!isCollapsed ? 'exec-chevron-open' : ''}" aria-hidden="true" />
        </button>
      {:else}
        <span class="w-4 shrink-0"></span>
      {/if}

      <span class="shrink-0 {statusTone(node.status)}" aria-hidden="true">
        {#if node.status === "running"}
          <LoaderCircle size={12} class="animate-spin" />
        {:else if node.status === "error"}
          <CircleX size={12} />
        {:else if node.status === "denied" || node.status === "interrupted"}
          <Ban size={12} />
        {:else}
          <CircleCheck size={12} />
        {/if}
      </span>

      {#if node.kind === "subagent"}
        <span class="gp-chip shrink-0" data-tone="accent">
          <Bot size={10} aria-hidden="true" /> {node.name}
        </span>
      {:else}
        <span class="font-medium text-textPrimary shrink-0">{node.name}</span>
      {/if}

      <span class="truncate font-mono text-meta text-textMuted flex-1 min-w-0" title={node.label}>
        {node.label}
      </span>

      {#if formatDuration(node)}
        <span class="text-micro text-textMuted font-mono shrink-0">{formatDuration(node)}</span>
      {/if}

      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="ghost"
        data-size="sm"
        onclick={() => inspectNode(node.id)}
        title="Inspect output for {node.name}"
      >
        Inspect
      </button>
    </div>

    {#if hasDetails && !isCollapsed}
      <div class="exec-tree-children">
        {#if node.prose.length > 0}
          <div class="exec-prose-list flex flex-col gap-1.5 my-1 ml-5 pl-2.5">
            {#each node.prose as prose, idx (prose.seq + ":" + idx)}
              <div class="exec-prose-card rounded px-2.5 py-1.5 text-meta">
                <div class="flex items-center gap-1.5 text-micro text-textMuted mb-0.5">
                  {#if prose.kind === "thinking"}
                    <Brain size={10} class="shrink-0" aria-hidden="true" />
                    <span>Subagent thinking</span>
                  {:else}
                    <MessageSquareText size={10} class="shrink-0" aria-hidden="true" />
                    <span>Subagent note</span>
                  {/if}
                  <span class="font-mono">#{prose.seq}</span>
                </div>
                <div class="whitespace-pre-wrap text-textPrimary select-text">{prose.text}</div>
              </div>
            {/each}
          </div>
        {/if}
        {#each entry.children as child (child.node.id)}
          {@render renderTreeNode(child, depth + 1)}
        {/each}
      </div>
    {/if}
  </div>
{/snippet}

<aside class="exec-inspector flex flex-col h-full min-h-0 bg-surface/35" aria-label="Execution Inspector" data-testid="mavi-exec-inspector">
  <header class="exec-head flex items-center justify-between gap-2 px-3 py-2">
    <div class="flex items-center gap-2 min-w-0">
      <Activity size={14} class="text-accent shrink-0" aria-hidden="true" />
      <span class="text-xs font-semibold text-textPrimary truncate">Execution Inspector</span>
      {#if sharedDrawer}
        <span class="gp-chip shrink-0" data-tone="neutral" title={threadTitle ? `Following active pane: ${threadTitle}` : "Following active pane"}>
          Active pane
        </span>
      {/if}
    </div>
    {#if onHide}
      <button type="button" class="gp-icon-btn shrink-0" aria-label="Hide inspector" title="Hide inspector" onclick={onHide}>
        <X size={14} aria-hidden="true" />
      </button>
    {/if}
  </header>

  <div class="exec-tabs flex items-center gap-1 px-3 py-1.5" role="tablist" aria-label="Inspector sections">
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === "context"}
      class="exec-tab text-meta"
      class:exec-tab-active={activeTab === "context"}
      data-testid="exec-tab-context"
      onclick={() => (activeTab = "context")}
    >
      <Cpu size={12} aria-hidden="true" />
      <span>Context & Usage</span>
    </button>
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === "output"}
      class="exec-tab text-meta"
      class:exec-tab-active={activeTab === "output"}
      data-testid="exec-tab-output"
      onclick={() => (activeTab = "output")}
    >
      <Terminal size={12} aria-hidden="true" />
      <span>Live Output</span>
      {#if nodes.length > 0}
        <span class="gp-chip" data-kind="count" data-tone="neutral">{nodes.length}</span>
      {/if}
    </button>
    <button
      type="button"
      role="tab"
      aria-selected={activeTab === "subagents"}
      class="exec-tab text-meta"
      class:exec-tab-active={activeTab === "subagents"}
      data-testid="exec-tab-subagents"
      onclick={() => (activeTab = "subagents")}
    >
      <GitBranch size={12} aria-hidden="true" />
      <span>Subagent Tree</span>
      {#if subagentCount > 0}
        <span class="gp-chip" data-kind="count" data-tone={activeSubagentCount > 0 ? "accent" : "neutral"}>{subagentCount}</span>
      {/if}
    </button>
  </div>

  <!-- Compact Context Summary Bar -->
  <div class="exec-summary-bar px-3 py-2 flex flex-col gap-1.5" data-testid="exec-context-summary">
    <div class="flex items-center justify-between gap-2 text-micro">
      <span class="font-medium text-textPrimary">Context Window</span>
      {#if fillPct !== null && context?.effective_window}
        <span class="font-mono text-textMuted">
          <strong class="text-textPrimary">{fillPct}%</strong> used · {formatTokens(context.context_used_tokens)} / {formatTokens(context.effective_window)}
        </span>
      {:else if context && context.context_used_tokens > 0}
        <span class="font-mono text-textMuted">{formatTokens(context.context_used_tokens)} tokens</span>
      {:else}
        <span class="text-textMuted">Waiting for usage telemetry</span>
      {/if}
    </div>
    <div class="exec-gauge-track relative h-1.5 w-full rounded-full overflow-hidden">
      <div
        class="exec-gauge-fill h-full rounded-full"
        data-tone={gaugeTone(fillPct)}
        style:width="{fillPct ?? 0}%"
      ></div>
      {#if compactPct !== null}
        <div
          class="exec-gauge-marker absolute top-0 bottom-0 w-0.5"
          style:left="{compactPct}%"
          title="Autocompact threshold ({Math.round(compactPct)}%)"
        ></div>
      {/if}
    </div>
    <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
      <div class="flex items-center gap-2 min-w-0">
        {#if context && context.cache_hit_ratio > 0}
          <span>Cache hit <strong class="text-textPrimary font-mono">{Math.round(context.cache_hit_ratio * 100)}%</strong></span>
        {/if}
      </div>
      {#if graph}
        <span class="font-mono shrink-0" title="In-memory tool output buffer usage">
          {formatBytes(graph.total_output_bytes)} / {formatBytes(MAX_EXEC_OUTPUT_BYTES)}
        </span>
      {/if}
    </div>
  </div>

  <!-- Tab Panels -->
  <div class="exec-body flex-1 min-h-0 flex flex-col overflow-hidden">
    {#if activeTab === "context"}
      <div class="flex-1 overflow-y-auto p-3 flex flex-col gap-3" role="tabpanel" aria-label="Context and Usage">
        <section class="gp-card p-3 flex flex-col gap-2">
          <div class="flex items-center justify-between gap-2">
            <h3 class="text-xs font-semibold text-textPrimary">Window & Autocompact</h3>
            {#if context?.model}
              <span class="gp-chip font-mono" data-tone="neutral">{context.model}</span>
            {/if}
          </div>
          {#if context}
            <div class="grid grid-cols-2 gap-2 text-meta">
              <div class="exec-stat rounded p-2">
                <div class="text-micro text-textMuted">Used Context</div>
                <div class="font-mono font-semibold text-textPrimary">{formatTokens(context.context_used_tokens)}</div>
              </div>
              <div class="exec-stat rounded p-2">
                <div class="text-micro text-textMuted">Context Limit</div>
                <div class="font-mono font-semibold text-textPrimary">
                  {context.effective_window ? formatTokens(context.effective_window) : "—"}
                </div>
              </div>
              <div class="exec-stat rounded p-2">
                <div class="text-micro text-textMuted">Autocompact</div>
                <div class="font-mono font-semibold text-textPrimary">
                  {#if context.autocompact_threshold}
                    {formatTokens(context.autocompact_threshold)}
                    {#if compactPct !== null}({Math.round(compactPct)}%){/if}
                  {:else if !context.autocompact_enabled}
                    Disabled
                  {:else}
                    —
                  {/if}
                </div>
              </div>
              <div class="exec-stat rounded p-2">
                <div class="text-micro text-textMuted">Cache Hit Ratio</div>
                <div class="font-mono font-semibold text-textPrimary">
                  {context.cache_hit_ratio > 0 ? `${Math.round(context.cache_hit_ratio * 100)}%` : "—"}
                </div>
              </div>
            </div>
          {:else}
            <p class="text-meta text-textMuted">No context telemetry reported yet for this session.</p>
          {/if}
        </section>

        {#if context}
          <section class="gp-card p-3 flex flex-col gap-2">
            <h3 class="text-xs font-semibold text-textPrimary">Token Breakdown</h3>
            <div class="grid grid-cols-2 gap-1.5 text-meta">
              <div class="flex items-center justify-between px-2 py-1 rounded exec-stat">
                <span class="text-textMuted">Input</span>
                <span class="font-mono text-textPrimary">{formatTokens(context.input_tokens)}</span>
              </div>
              <div class="flex items-center justify-between px-2 py-1 rounded exec-stat">
                <span class="text-textMuted">Cache Read</span>
                <span class="font-mono text-ok">{formatTokens(context.cache_read_tokens)}</span>
              </div>
              <div class="flex items-center justify-between px-2 py-1 rounded exec-stat">
                <span class="text-textMuted">Cache Write</span>
                <span class="font-mono text-textPrimary">{formatTokens(context.cache_creation_tokens)}</span>
              </div>
              <div class="flex items-center justify-between px-2 py-1 rounded exec-stat">
                <span class="text-textMuted">Output</span>
                <span class="font-mono text-accent">{formatTokens(context.output_tokens)}</span>
              </div>
              {#if context.thinking_tokens > 0}
                <div class="flex items-center justify-between px-2 py-1 rounded exec-stat col-span-2">
                  <span class="text-textMuted">Reasoning / Thinking</span>
                  <span class="font-mono text-textPrimary">{formatTokens(context.thinking_tokens)}</span>
                </div>
              {/if}
            </div>
          </section>
        {/if}

        <section class="gp-card p-3 flex flex-col gap-2">
          <h3 class="text-xs font-semibold text-textPrimary">Per-Turn Breakdown</h3>
          {#if graph && graph.turns.length > 0}
            <div class="overflow-x-auto">
              <table class="exec-table w-full text-left text-micro font-mono">
                <thead>
                  <tr class="text-textMuted">
                    <th class="py-1 pr-2">Turn</th>
                    <th class="py-1 px-2 text-right">In</th>
                    <th class="py-1 px-2 text-right">Cache</th>
                    <th class="py-1 px-2 text-right">Out</th>
                    <th class="py-1 pl-2 text-right">Cost</th>
                  </tr>
                </thead>
                <tbody>
                  {#each graph.turns as row (row.turn)}
                    <tr>
                      <td class="py-1 pr-2 text-textPrimary">#{row.turn}</td>
                      <td class="py-1 px-2 text-right text-textMuted">{formatTokens(row.input_tokens)}</td>
                      <td class="py-1 px-2 text-right text-ok">{formatTokens(row.cache_read_tokens)}</td>
                      <td class="py-1 px-2 text-right text-accent">{formatTokens(row.output_tokens)}</td>
                      <td class="py-1 pl-2 text-right text-textPrimary">
                        {row.cost_usd > 0 ? `$${row.cost_usd.toFixed(2)}` : "—"}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {:else}
            <p class="text-meta text-textMuted">Turn usage snapshots will appear here as turns complete.</p>
          {/if}
        </section>
      </div>
    {:else if activeTab === "output"}
      <div class="flex-1 min-h-0 flex flex-col" role="tabpanel" aria-label="Live Output">
        {#if nodes.length > 0}
          <div class="exec-node-picker flex items-center gap-1.5 px-3 py-2 overflow-x-auto" aria-label="Tool calls">
            {#each nodes as node (node.id)}
              {@const active = effectiveNode?.id === node.id}
              <button
                type="button"
                class="gp-chip shrink-0"
                data-tone={active ? "accent" : "neutral"}
                title="{node.name}: {node.label}"
                onclick={() => {
                  selectedNodeId = node.id;
                  scrollTop = 0;
                  if (logScroller) logScroller.scrollTop = 0;
                }}
              >
                <span class="exec-dot rounded-full" data-status={node.status} aria-hidden="true"></span>
                <span class="font-medium text-textPrimary">{node.name}</span>
                <span class="font-mono text-textMuted truncate max-w-28">{node.label}</span>
              </button>
            {/each}
          </div>

          <div class="exec-log-toolbar flex items-center gap-1.5 px-3 py-1.5">
            <div class="exec-filter flex items-center gap-1.5 flex-1 min-w-0 rounded px-2 py-1">
              <Search size={11} class="text-textMuted shrink-0" aria-hidden="true" />
              <input
                type="text"
                class="bg-transparent border-0 outline-none text-meta text-textPrimary w-full min-w-0"
                placeholder="Filter output…"
                aria-label="Filter tool output"
                bind:value={filterQuery}
              />
              {#if filterQuery}
                <span class="text-micro font-mono text-textMuted shrink-0">
                  {filteredLines.length}/{rawLines.length}
                </span>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-variant={followTail ? "primary" : "ghost"}
              data-size="sm"
              aria-pressed={followTail}
              title="Follow live tail"
              onclick={toggleFollowTail}
            >
              <ArrowDownToLine size={11} aria-hidden="true" />
              <span>Follow</span>
            </button>
            <button
              type="button"
              class="gp-icon-btn shrink-0"
              data-size="sm"
              aria-label={copied ? "Copied output" : "Copy output"}
              title={copied ? "Copied" : "Copy output"}
              disabled={!effectiveNode?.output}
              onclick={copySelectedOutput}
            >
              {#if copied}
                <Check size={12} class="text-ok" aria-hidden="true" />
              {:else}
                <Copy size={12} aria-hidden="true" />
              {/if}
            </button>
          </div>

          {#if effectiveNode?.output_evicted}
            <div class="gp-notice mx-3 mt-1.5 text-micro flex items-center gap-1.5" data-tone="warn" role="status">
              <TriangleAlert size={11} class="shrink-0" aria-hidden="true" />
              <span>Earlier output evicted to keep the session buffer within {formatBytes(MAX_EXEC_OUTPUT_BYTES)}.</span>
            </div>
          {/if}

          <div
            bind:this={logScroller}
            class="exec-log-view flex-1 min-h-0 overflow-auto font-mono text-micro select-text"
            onscroll={handleLogScroll}
            data-testid="exec-log-viewport"
          >
            {#if filteredLines.length === 0}
              <p class="p-4 text-meta text-textMuted text-center">
                {rawLines.length === 0
                  ? effectiveNode?.status === "running"
                    ? "Waiting for command output…"
                    : "No output captured for this tool call."
                  : "No lines match the current filter."}
              </p>
            {:else}
              <div class="relative w-full" style:height="{windowSlice.totalHeight}px">
                <div class="absolute left-0 right-0" style:transform="translateY({windowSlice.offsetY}px)">
                  {#each visibleLines as line (line.lineNo)}
                    <div class="exec-log-line flex items-start gap-2.5 px-3" style:height="{LOG_ROW_HEIGHT}px">
                      <span class="exec-line-no select-none text-right shrink-0">{line.lineNo}</span>
                      <span class="whitespace-pre text-textPrimary">{line.text}</span>
                    </div>
                  {/each}
                </div>
              </div>
            {/if}
          </div>
        {:else}
          <div class="flex-1 flex flex-col items-center justify-center p-6 text-center gap-1.5">
            <Terminal size={20} class="text-textMuted" aria-hidden="true" />
            <p class="text-xs font-medium text-textPrimary">No tool output yet</p>
            <p class="text-meta text-textMuted">Select Inspect on any tool call or command to stream its full output here.</p>
          </div>
        {/if}
      </div>
    {:else}
      <div class="flex-1 overflow-y-auto p-2 flex flex-col gap-1" role="tabpanel" aria-label="Subagent Tree">
        {#if subagentRoots.length > 0}
          {#each subagentRoots as rootEntry (rootEntry.node.id)}
            {@render renderTreeNode(rootEntry, 0)}
          {/each}
        {:else}
          <div class="flex-1 flex flex-col items-center justify-center p-6 text-center gap-1.5">
            <GitBranch size={20} class="text-textMuted" aria-hidden="true" />
            <p class="text-xs font-medium text-textPrimary">No subagent calls yet</p>
            <p class="text-meta text-textMuted">Task and Agent invocations, nested tool calls, and subagent notes appear here.</p>
          </div>
        {/if}
      </div>
    {/if}
  </div>

  <!-- Collapsible bottom Subagent Tree mini preview bar -->
  {#if activeTab !== "subagents" && subagentCount > 0}
    <button
      type="button"
      class="exec-mini-bar flex items-center justify-between gap-2 px-3 py-2 text-left text-micro"
      data-testid="exec-subagent-mini-bar"
      onclick={() => (activeTab = "subagents")}
    >
      <span class="flex items-center gap-1.5 text-textPrimary font-medium min-w-0">
        <GitBranch size={12} class="text-accent shrink-0" aria-hidden="true" />
        <span class="truncate">Subagent Tree</span>
        <span class="text-textMuted font-normal">
          · {activeSubagentCount > 0 ? `${activeSubagentCount} active` : `${subagentCount} ${subagentCount === 1 ? "agent" : "agents"}`}
          {#if childToolCount > 0}({childToolCount} {childToolCount === 1 ? "call" : "calls"}){/if}
        </span>
      </span>
      <ChevronRight size={12} class="text-textMuted shrink-0" aria-hidden="true" />
    </button>
  {/if}
</aside>

<style>
  .exec-head {
    border-bottom: 1px solid var(--gp-edge-soft);
    min-height: 44px;
  }
  .exec-tabs {
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.35);
    overflow-x: auto;
  }
  .exec-tab {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 4px 7px;
    white-space: nowrap;
    flex-shrink: 0;
    border-radius: var(--gp-r-sm);
    color: rgb(var(--c-text-muted));
    transition: color var(--gp-dur-fast) var(--gp-ease-effect), background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .exec-tab:hover {
    color: rgb(var(--c-text));
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .exec-tab-active {
    color: rgb(var(--c-text));
    background: rgb(var(--c-surface-hover) / 0.9);
    font-weight: 500;
  }
  .exec-summary-bar {
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-bg) / 0.35);
  }
  .exec-gauge-track {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .exec-gauge-fill {
    background: rgb(var(--c-accent));
  }
  .exec-gauge-fill[data-tone="warn"] {
    background: rgb(var(--c-warn));
  }
  .exec-gauge-fill[data-tone="danger"] {
    background: rgb(var(--c-danger));
  }
  .exec-gauge-marker {
    background: rgb(var(--c-warn));
  }
  .exec-stat {
    background: rgb(var(--c-bg) / 0.35);
    border: 1px solid var(--gp-edge-soft);
  }
  .exec-table th,
  .exec-table td {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .exec-node-picker {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .exec-dot {
    width: 6px;
    height: 6px;
    background: rgb(var(--c-ok));
    flex-shrink: 0;
  }
  .exec-dot[data-status="running"] {
    background: rgb(var(--c-accent));
  }
  .exec-dot[data-status="error"] {
    background: rgb(var(--c-danger));
  }
  .exec-dot[data-status="denied"],
  .exec-dot[data-status="interrupted"] {
    background: rgb(var(--c-warn));
  }
  .exec-log-toolbar {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .exec-filter {
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
  }
  .exec-log-view {
    background: rgb(var(--c-bg) / 0.65);
  }
  .exec-log-line {
    line-height: 20px;
  }
  .exec-log-line:hover {
    background: rgb(var(--c-surface-hover) / 0.35);
  }
  .exec-line-no {
    width: 2.5rem;
    color: rgb(var(--c-text-muted) / 0.65);
  }
  .exec-tree-row:hover {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .exec-prose-list {
    border-left: 1px solid var(--gp-edge);
  }
  .exec-prose-card {
    background: rgb(var(--c-bg) / 0.35);
    border: 1px solid var(--gp-edge-soft);
  }
  :global(.exec-chevron) {
    transition: transform var(--gp-dur-fast) var(--gp-ease-effect);
  }
  :global(.exec-chevron-open) {
    transform: rotate(90deg);
  }
  .exec-mini-bar {
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.65);
    transition: background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .exec-mini-bar:hover {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
</style>
