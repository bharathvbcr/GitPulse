<script lang="ts">
  import { onMount } from "svelte";
  import { Activity, RefreshCw } from "@lucide/svelte";
  import {
    formatPayloadBytes,
    getMcpInspectorStats,
    type McpInspectorStats,
  } from "../../insights/searchInspector";
  import { formatError } from "../../ui/formatError";

  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let stats = $state<McpInspectorStats | null>(null);

  const toolRows = $derived(
    stats
      ? Object.entries(stats.by_tool).sort(
          (a, b) => b[1].calls - a[1].calls || a[0].localeCompare(b[0]),
        )
      : [],
  );

  async function refresh() {
    loading = true;
    errorMsg = null;
    try {
      stats = await getMcpInspectorStats();
    } catch (err) {
      errorMsg = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void refresh();
  });
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3" data-testid="agent-history-mcp-stats">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <span class="gp-label flex items-center gap-1.5">
      <Activity size={12} />
      <span>MCP tool statistics</span>
    </span>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={() => void refresh()}
      disabled={loading}
      data-testid="mcp-stats-refresh"
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </div>

  {#if errorMsg}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{errorMsg}</div>
  {:else if loading && !stats}
    <p class="text-meta text-textMuted">Loading MCP tool statistics…</p>
  {:else if stats}
    {#if stats.total_recorded > stats.retained}
      <div class="gp-notice text-micro" data-tone="warn" role="status">
        The live MCP ring buffer retains the newest {stats.retained} of {stats.total_recorded} recorded calls; averages and per-tool totals reflect retained calls.
      </div>
    {/if}

    <div class="grid grid-cols-2 md:grid-cols-4 gap-2" data-testid="mcp-stats-summary">
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Total recorded calls</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-total">{stats.total_recorded}</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Errors</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-errors">{stats.error_count}</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Deadline expirations</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-deadlines">{stats.deadline_expired_count}</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Incomplete walks</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-walks">{stats.walk_incomplete_count}</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Average latency</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-avg-latency">{stats.avg_latency_ms}ms</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">p95 latency</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-p95-latency">{stats.p95_latency_ms}ms</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Total payload</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-payload">{formatPayloadBytes(stats.total_payload_bytes)}</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-0.5">
        <span class="text-micro text-textMuted">Truncated responses</span>
        <span class="font-mono text-sm text-textPrimary" data-testid="mcp-stat-truncated">{stats.truncated_count}</span>
      </div>
    </div>

    <section class="flex-1 gp-card p-3 flex flex-col min-h-0 overflow-hidden" aria-label="Per-tool MCP metrics">
      {#if toolRows.length === 0}
        <div class="gp-notice text-meta" data-tone="neutral" role="status">
          No MCP tool invocations have been recorded in this session yet.
        </div>
      {:else}
        <div class="flex-1 overflow-auto">
          <table class="w-full text-meta border-collapse" data-testid="mcp-stats-table">
            <thead>
              <tr class="text-left text-micro text-textMuted">
                <th class="py-1.5 pr-3">Tool</th>
                <th class="py-1.5 pr-3">Calls</th>
                <th class="py-1.5 pr-3">Errors</th>
                <th class="py-1.5 pr-3">Avg latency</th>
                <th class="py-1.5 pr-3">Max latency</th>
                <th class="py-1.5">Total payload</th>
              </tr>
            </thead>
            <tbody>
              {#each toolRows as [toolName, row] (toolName)}
                <tr class="hover:bg-surfaceHover/40" data-testid="mcp-stats-tool-row">
                  <td class="py-1.5 pr-3 font-mono text-xs text-textPrimary">{toolName}</td>
                  <td class="py-1.5 pr-3 font-mono text-micro">{row.calls}</td>
                  <td class="py-1.5 pr-3">
                    <span class="gp-chip" data-tone={row.errors > 0 ? "danger" : "ok"}>{row.errors}</span>
                  </td>
                  <td class="py-1.5 pr-3 font-mono text-micro">{row.avg_latency_ms}ms</td>
                  <td class="py-1.5 pr-3 font-mono text-micro">{row.max_latency_ms}ms</td>
                  <td class="py-1.5 font-mono text-micro">{formatPayloadBytes(row.total_payload_bytes)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {/if}
</div>
