import { describe, expect, it } from "vitest";
import {
  applyExecUpdates,
  autocompactMarkerPct,
  buildSubagentTree,
  contextFillPct,
  emptyExecGraph,
  formatBytes,
  formatTokens,
  virtualWindow,
} from "./execGraph";
import type { ExecContextTelemetry, ExecNode } from "./types";

function sampleContext(overrides: Partial<ExecContextTelemetry> = {}): ExecContextTelemetry {
  return {
    model: "claude-sonnet-4-5",
    effective_window: 200_000,
    autocompact_threshold: 160_000,
    autocompact_enabled: true,
    context_used_tokens: 120_000,
    input_tokens: 12_000,
    output_tokens: 3_000,
    cache_read_tokens: 96_000,
    cache_creation_tokens: 12_000,
    thinking_tokens: 500,
    cache_hit_ratio: 0.8,
    cost_usd: 0.14,
    ...overrides,
  };
}

function sampleNode(id: string, overrides: Partial<ExecNode> = {}): ExecNode {
  return {
    id,
    parent_id: null,
    kind: "tool",
    name: "Bash",
    label: "npm test",
    status: "running",
    turn: 1,
    seq: 1,
    started_at_ms: 1000,
    ended_at_ms: null,
    exit_code: null,
    output: "",
    output_bytes: 0,
    output_evicted: false,
    prose: [],
    ...overrides,
  };
}

describe("execGraph helpers", () => {
  it("applies node upserts, output chunks, prose, eviction, context, and turn snapshots", () => {
    const initial = emptyExecGraph("s1");
    const graph = applyExecUpdates(
      initial,
      [
        { kind: "context", context: sampleContext() },
        { kind: "node_upsert", node: sampleNode("n1", { kind: "subagent", name: "Task" }) },
        { kind: "output_chunk", node_id: "n1", seq: 3, chunk: "line 1\n", replace: false, output_bytes: 7, total_output_bytes: 7 },
        { kind: "output_chunk", node_id: "n1", seq: 4, chunk: "line 2", replace: false, output_bytes: 13, total_output_bytes: 13 },
        {
          kind: "subagent_prose",
          node_id: "n1",
          entry: { seq: 5, kind: "thinking", text: "planning", at_ms: 1200 },
        },
        {
          kind: "turn_snapshot",
          snapshot: {
            turn: 1,
            seq: 6,
            input_tokens: 12_000,
            output_tokens: 3_000,
            cache_read_tokens: 96_000,
            cache_creation_tokens: 12_000,
            thinking_tokens: 500,
            context_used_tokens: 120_000,
            cost_usd: 0.14,
          },
        },
        { kind: "output_evicted", node_id: "n1", evicted_bytes: 13, total_output_bytes: 0 },
      ],
      7,
    );

    expect(graph.last_seq).toBe(7);
    expect(graph.context.context_used_tokens).toBe(120_000);
    expect(graph.turns).toHaveLength(1);
    expect(graph.nodes).toHaveLength(1);
    expect(graph.nodes[0]!.output).toBe("");
    expect(graph.nodes[0]!.output_evicted).toBe(true);
    expect(graph.nodes[0]!.prose).toHaveLength(1);
    expect(graph.evicted_output_bytes).toBe(13);
    expect(graph.total_output_bytes).toBe(0);
  });

  it("computes context fill and autocompact percentages cleanly", () => {
    expect(contextFillPct(null)).toBeNull();
    expect(contextFillPct(sampleContext({ effective_window: null }))).toBeNull();
    expect(contextFillPct(sampleContext({ context_used_tokens: 124_200, effective_window: 200_000 }))).toBe(62);
    expect(autocompactMarkerPct(sampleContext({ autocompact_threshold: 160_000, effective_window: 200_000 }))).toBe(80);
  });

  it("builds a nested subagent tree grouping child tool calls under parent Task nodes", () => {
    const parent = sampleNode("task-1", { kind: "subagent", name: "Task" });
    const child = sampleNode("bash-1", { parent_id: "task-1", kind: "tool", name: "Bash" });
    const standalone = sampleNode("read-1", { kind: "tool", name: "Read" });

    const tree = buildSubagentTree([parent, child, standalone]);
    expect(tree).toHaveLength(1);
    expect(tree[0]!.node.id).toBe("task-1");
    expect(tree[0]!.children).toHaveLength(1);
    expect(tree[0]!.children[0]!.node.id).toBe("bash-1");
  });

  it("computes virtualWindow slices with overscan and clamps bounds", () => {
    const win = virtualWindow(1000, 400, 200, 20, 5);
    expect(win.start).toBe(15);
    expect(win.end).toBe(35);
    expect(win.offsetY).toBe(300);
    expect(win.totalHeight).toBe(20_000);

    const empty = virtualWindow(0, 0, 200, 20);
    expect(empty).toEqual({ start: 0, end: 0, offsetY: 0, totalHeight: 0 });
  });

  it("formats token counts and byte sizes", () => {
    expect(formatTokens(950)).toBe("950");
    expect(formatTokens(4_200)).toBe("4.2k");
    expect(formatTokens(124_200)).toBe("124k");
    expect(formatTokens(1_500_000)).toBe("1.5M");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2048)).toBe("2.0 KiB");
    expect(formatBytes(16 * 1024 * 1024)).toBe("16.0 MiB");
  });
});
