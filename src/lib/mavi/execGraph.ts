/**
 * Pure state helpers for the Mavi Execution Inspector dock:
 * - Applies incremental `mavi-exec-stream` updates onto a `MaviExecGraph`.
 * - Computes context fill %, autocompact threshold position, and formatted token counts.
 * - Builds a hierarchical Subagent Tree from flat `ExecNode[]`.
 * - Computes virtualized log line windows so large command outputs render with O(viewport) DOM nodes.
 */
import type {
  ExecContextTelemetry,
  ExecNode,
  ExecStreamUpdate,
  MaviExecGraph,
} from "./types";

export function emptyExecContext(): ExecContextTelemetry {
  return {
    model: null,
    effective_window: null,
    autocompact_threshold: null,
    autocompact_enabled: false,
    context_used_tokens: 0,
    input_tokens: 0,
    output_tokens: 0,
    cache_read_tokens: 0,
    cache_creation_tokens: 0,
    thinking_tokens: 0,
    cache_hit_ratio: 0,
    cost_usd: 0,
  };
}

export function emptyExecGraph(sessionId = ""): MaviExecGraph {
  return {
    session_id: sessionId,
    context: emptyExecContext(),
    turns: [],
    nodes: [],
    total_output_bytes: 0,
    evicted_output_bytes: 0,
    last_seq: 0,
  };
}

/**
 * Applies a batch of incremental `ExecStreamUpdate`s in place (immutable top-level
 * reference returned for Svelte reactivity).
 */
export function applyExecUpdates(
  current: MaviExecGraph,
  updates: readonly ExecStreamUpdate[],
  batchSeq: number,
): MaviExecGraph {
  if (updates.length === 0) return current;
  let context = current.context;
  let turns = current.turns;
  let nodes = current.nodes;
  let totalOutputBytes = current.total_output_bytes;
  let evictedOutputBytes = current.evicted_output_bytes;
  let lastSeq = Math.max(current.last_seq, batchSeq);

  let turnsCloned = false;
  let nodesCloned = false;
  const ensureTurns = () => {
    if (!turnsCloned) {
      turns = [...turns];
      turnsCloned = true;
    }
    return turns;
  };
  const ensureNodes = () => {
    if (!nodesCloned) {
      nodes = [...nodes];
      nodesCloned = true;
    }
    return nodes;
  };

  for (const update of updates) {
    switch (update.kind) {
      case "context":
        context = { ...update.context };
        break;
      case "turn_snapshot": {
        const list = ensureTurns();
        const existingIdx = list.findIndex((t) => t.turn === update.snapshot.turn && t.seq === update.snapshot.seq);
        if (existingIdx >= 0) list[existingIdx] = update.snapshot;
        else list.push(update.snapshot);
        break;
      }
      case "node_upsert": {
        const list = ensureNodes();
        const idx = list.findIndex((n) => n.id === update.node.id);
        if (idx >= 0) {
          const prev = list[idx]!;
          list[idx] = {
            ...update.node,
            // Preserve buffered output/prose if an upsert carries empty fields during status update.
            output: update.node.output || prev.output,
            output_bytes: update.node.output_bytes || prev.output_bytes,
            prose: update.node.prose.length >= prev.prose.length ? update.node.prose : prev.prose,
          };
        } else {
          list.push({ ...update.node, prose: [...update.node.prose] });
        }
        break;
      }
      case "output_chunk": {
        const list = ensureNodes();
        const idx = list.findIndex((n) => n.id === update.node_id);
        if (idx >= 0) {
          const prev = list[idx]!;
          const nextOutput = update.replace ? update.chunk : prev.output + update.chunk;
          list[idx] = {
            ...prev,
            output: nextOutput,
            output_bytes: update.output_bytes,
          };
        }
        totalOutputBytes = update.total_output_bytes;
        lastSeq = Math.max(lastSeq, update.seq);
        break;
      }
      case "subagent_prose": {
        const list = ensureNodes();
        const idx = list.findIndex((n) => n.id === update.node_id);
        if (idx >= 0) {
          const prev = list[idx]!;
          const already = prev.prose.some(
            (p) => p.seq === update.entry.seq && p.kind === update.entry.kind && p.text === update.entry.text,
          );
          if (!already) {
            list[idx] = {
              ...prev,
              prose: [...prev.prose, update.entry],
            };
          }
        }
        break;
      }
      case "output_evicted": {
        const list = ensureNodes();
        const idx = list.findIndex((n) => n.id === update.node_id);
        if (idx >= 0) {
          const prev = list[idx]!;
          list[idx] = {
            ...prev,
            output: "",
            output_bytes: 0,
            output_evicted: true,
          };
        }
        evictedOutputBytes += update.evicted_bytes;
        totalOutputBytes = update.total_output_bytes;
        break;
      }
    }
  }

  return {
    session_id: current.session_id,
    context,
    turns,
    nodes,
    total_output_bytes: totalOutputBytes,
    evicted_output_bytes: evictedOutputBytes,
    last_seq: lastSeq,
  };
}

/** Context window fill percentage (0..100), or null when window size is unknown. */
export function contextFillPct(ctx: ExecContextTelemetry | null | undefined): number | null {
  if (!ctx || !ctx.effective_window || ctx.effective_window <= 0) return null;
  const pct = Math.round((ctx.context_used_tokens / ctx.effective_window) * 100);
  return Math.max(0, Math.min(100, pct));
}

/** Autocompact threshold position percentage (0..100) along the context bar. */
export function autocompactMarkerPct(ctx: ExecContextTelemetry | null | undefined): number | null {
  if (!ctx || !ctx.effective_window || !ctx.autocompact_threshold || ctx.effective_window <= 0) return null;
  const pct = (ctx.autocompact_threshold / ctx.effective_window) * 100;
  return Math.max(0, Math.min(100, pct));
}

/** Compact human-readable token count (`54k`, `1.2M`, `317`). */
export function formatTokens(count: number): string {
  if (!Number.isFinite(count) || count <= 0) return "0";
  if (count >= 1_000_000) return `${(count / 1_000_000).toFixed(count >= 10_000_000 ? 0 : 1)}M`;
  if (count >= 10_000) return `${Math.round(count / 1_000)}k`;
  if (count >= 1_000) return `${(count / 1_000).toFixed(1)}k`;
  return String(Math.round(count));
}

/** Compact human-readable byte size (`12.4 KB`, `1.8 MB`). */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

export interface SubagentTreeNode {
  readonly node: ExecNode;
  readonly children: SubagentTreeNode[];
  readonly toolCount: number;
  readonly activeCount: number;
}

/**
 * Builds a forest of root `Task` / `Agent` subagent trees, each carrying its
 * nested child tool calls and nested child subagents.
 */
export function buildSubagentTree(nodes: readonly ExecNode[]): SubagentTreeNode[] {
  const byId = new Map<string, ExecNode>();
  const childrenByParent = new Map<string, ExecNode[]>();
  for (const n of nodes) {
    byId.set(n.id, n);
    if (n.parent_id) {
      const list = childrenByParent.get(n.parent_id) ?? [];
      list.push(n);
      childrenByParent.set(n.parent_id, list);
    }
  }

  const visited = new Set<string>();
  const build = (node: ExecNode): SubagentTreeNode => {
    visited.add(node.id);
    const rawChildren = childrenByParent.get(node.id) ?? [];
    const children: SubagentTreeNode[] = [];
    let toolCount = 0;
    let activeCount = node.status === "running" ? 1 : 0;
    for (const child of rawChildren) {
      if (visited.has(child.id)) continue;
      const built = build(child);
      children.push(built);
      toolCount += (child.kind === "tool" ? 1 : 0) + built.toolCount;
      activeCount += built.activeCount;
    }
    return { node, children, toolCount, activeCount };
  };

  const roots: SubagentTreeNode[] = [];
  for (const n of nodes) {
    const isRootSubagent =
      n.kind === "subagent" && (!n.parent_id || !byId.has(n.parent_id));
    if (isRootSubagent && !visited.has(n.id)) {
      roots.push(build(n));
    }
  }
  return roots;
}

export interface VirtualWindow {
  readonly start: number;
  readonly end: number;
  readonly offsetY: number;
  readonly totalHeight: number;
}

/**
 * Computes the visible line slice for a fixed-row-height virtualized log viewer.
 */
export function virtualWindow(
  totalLines: number,
  scrollTop: number,
  viewportHeight: number,
  lineHeight = 20,
  overscan = 12,
): VirtualWindow {
  if (totalLines <= 0) {
    return { start: 0, end: 0, offsetY: 0, totalHeight: 0 };
  }
  const safeLineHeight = Math.max(1, lineHeight);
  const safeViewport = Math.max(safeLineHeight, viewportHeight);
  const safeScroll = Math.max(0, scrollTop);
  const firstVisible = Math.floor(safeScroll / safeLineHeight);
  const visibleCount = Math.ceil(safeViewport / safeLineHeight);
  const start = Math.max(0, firstVisible - overscan);
  const end = Math.min(totalLines, firstVisible + visibleCount + overscan);
  return {
    start,
    end,
    offsetY: start * safeLineHeight,
    totalHeight: totalLines * safeLineHeight,
  };
}
