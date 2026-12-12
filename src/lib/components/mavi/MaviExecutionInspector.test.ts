import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviExecutionInspector from "./MaviExecutionInspector.svelte";
import MaviToolGroup from "./MaviToolGroup.svelte";
import MaviView from "./MaviView.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviExecGraph, MaviSummary, ToolItem } from "../../mavi/types";

function sampleGraph(): MaviExecGraph {
  return {
    session_id: "mavi-a",
    last_seq: 18,
    total_output_bytes: 512,
    evicted_output_bytes: 0,
    context: {
      model: "claude-sonnet-4-5",
      effective_window: 200_000,
      autocompact_threshold: 160_000,
      autocompact_enabled: true,
      context_used_tokens: 124_200,
      input_tokens: 14_200,
      output_tokens: 4_820,
      cache_read_tokens: 96_400,
      cache_creation_tokens: 13_600,
      thinking_tokens: 1_940,
      cache_hit_ratio: 0.776,
      cost_usd: 0.19,
    },
    turns: [
      {
        turn: 1,
        seq: 14,
        input_tokens: 14_200,
        output_tokens: 4_820,
        cache_read_tokens: 96_400,
        cache_creation_tokens: 13_600,
        thinking_tokens: 1_940,
        context_used_tokens: 124_200,
        cost_usd: 0.19,
      },
    ],
    nodes: [
      {
        id: "t-bash-1",
        parent_id: null,
        kind: "tool",
        name: "Bash",
        label: "cargo test",
        status: "ok",
        turn: 1,
        seq: 4,
        started_at_ms: 1000,
        ended_at_ms: 3500,
        exit_code: 0,
        output: "running 3 tests\ntest mavi::exec_store ... ok",
        output_bytes: 44,
        output_evicted: false,
        prose: [],
      },
      {
        id: "t-task-1",
        parent_id: null,
        kind: "subagent",
        name: "Task",
        label: "Audit timeout handlers",
        status: "running",
        turn: 1,
        seq: 9,
        started_at_ms: 4000,
        ended_at_ms: null,
        exit_code: null,
        output: "",
        output_bytes: 0,
        output_evicted: false,
        prose: [{ seq: 11, kind: "text", text: "Scanning src/refund.ts", at_ms: 4500 }],
      },
      {
        id: "t-grep-1",
        parent_id: "t-task-1",
        kind: "tool",
        name: "Grep",
        label: "gateway\\.",
        status: "ok",
        turn: 1,
        seq: 10,
        started_at_ms: 4200,
        ended_at_ms: 4400,
        exit_code: 0,
        output: "src/refund.ts:28: gateway.refund(req)",
        output_bytes: 37,
        output_evicted: false,
        prose: [],
      },
    ],
  };
}

function record(key: string, title: string): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title,
    target: { kind: "local", root: `/repo/${key}` },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
  };
}

function live(id: string): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    phase: "idle",
    conversation_id: null,
    pending: 0,
    turns: 1,
    cost_usd: 0.19,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
  } as MaviSummary;
}

describe("MaviExecutionInspector", () => {
  beforeEach(() => {
    maviStore.records = [record("a", "Audit gateway retries"), record("b", "Speed up tokenizer")];
    maviStore.summaries = { "mavi-a": live("mavi-a"), "mavi-b": live("mavi-b") };
    maviStore.timelines = { a: emptyThread(), b: emptyThread() };
    maviStore.execGraphs = { a: sampleGraph(), b: sampleGraph() };
    maviStore.sharedContext = {};
  });

  it("renders Context & Usage tab with fill percentage, autocompact marker, and per-turn table", () => {
    const html = render(MaviExecutionInspector, {
      props: { graph: sampleGraph(), activeTab: "context" },
    }).body;
    expect(html).toContain("Execution Inspector");
    expect(html).toContain("62%");
    expect(html).toContain("124k / 200k");
    expect(html).toContain("Cache hit");
    expect(html).toContain("78%");
    expect(html).toContain("Per-Turn Breakdown");
    expect(html).toContain("$0.19");
    expect(html).toContain('data-testid="exec-subagent-mini-bar"');
  });

  it("renders Live Output tab with virtualized log lines and tool selector pills", () => {
    const html = render(MaviExecutionInspector, {
      props: { graph: sampleGraph(), activeTab: "output", selectedNodeId: "t-bash-1" },
    }).body;
    expect(html).toContain('data-testid="exec-log-viewport"');
    expect(html).toContain("running 3 tests");
    expect(html).toContain("test mavi::exec_store ... ok");
    expect(html).toContain("cargo test");
  });

  it("renders Subagent Tree tab with nested child tool calls and retained subagent prose", () => {
    const html = render(MaviExecutionInspector, {
      props: { graph: sampleGraph(), activeTab: "subagents" },
    }).body;
    expect(html).toContain("Audit timeout handlers");
    expect(html).toContain("Scanning src/refund.ts");
    expect(html).toContain("Grep");
    expect(html).toContain("gateway\\.");
  });

  it("shows Active pane badge when rendered as a shared split-pane drawer", () => {
    const html = render(MaviExecutionInspector, {
      props: { graph: sampleGraph(), sharedDrawer: true, threadTitle: "Audit gateway retries" },
    }).body;
    expect(html).toContain("Active pane");
  });

  it("renders Inspect chips in MaviToolGroup rows when onInspectTool is provided", () => {
    const tool: ToolItem = {
      kind: "tool",
      id: "t-bash-1",
      turn: 1,
      name: "Bash",
      input: { command: "cargo test" },
      status: "ok",
      result: "ok",
      isError: false,
      patch: null,
      approval: null,
      background: false,
      parentToolUseId: null,
    };
    const html = render(MaviToolGroup, {
      props: {
        tools: [tool],
        summary: "Ran 1 command",
        failed: 0,
        running: null,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: true,
        onOpenFile: () => {},
        onInspectTool: () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-inspect-tool-btn"');
    expect(html).toContain("Inspect");
  });

  it("renders Context X% badge and Inspector dock switcher in MaviView", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-context-chip"');
    expect(html).toContain("Context 62%");
    expect(html).toContain('data-testid="mavi-inspector-toggle"');
    expect(html).toContain('data-testid="mavi-dock-inspector-tab"');
  });
});
