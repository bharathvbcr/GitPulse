/**
 * Verifies Codex and ACP backend wiring in Mavi's UI: thread header and rail
 * backend indicators, plus the new-thread composer's Codex/ACP initial states.
 */
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviNewThread from "./MaviNewThread.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

function record(key: string, title: string, extra: Partial<ThreadRecord> = {}): ThreadRecord {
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
    ...extra,
  };
}

function live(id: string, backend: "claude" | "codex" | "acp" = "claude"): MaviSummary {
  return {
    id,
    backend,
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    phase: "idle",
    conversation_id: null,
    pending: 0,
    turns: 0,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
  } as MaviSummary;
}

beforeEach(() => {
  maviStore.records = [
    record("c1", "Claude task"),
    record("x1", "Codex refactor", { backend: "codex" }),
    record("a1", "ACP review", { backend: "acp", launcherId: "gemini-acp" }),
  ];
  maviStore.summaries = {
    "mavi-c1": live("mavi-c1", "claude"),
    "mavi-x1": live("mavi-x1", "codex"),
    "mavi-a1": live("mavi-a1", "acp"),
  };
  maviStore.timelines = { c1: emptyThread(), x1: emptyThread(), a1: emptyThread() };
  maviStore.sharedContext = {};
});

describe("Mavi Codex & ACP UI indicators", () => {
  it("renders backend indicators in the rail and active thread headers", () => {
    maviStore.panes = [
      { id: "p1", key: "x1" },
      { id: "p2", key: "a1" },
    ];
    maviStore.focusedPaneId = "p1";

    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-rail-backend"');
    expect(html).toContain('data-testid="mavi-header-backend"');
    expect(html).toContain("Claude Code");
    expect(html).toContain("Codex");
    expect(html).toContain("ACP · gemini-acp");
  });

  it("renders Codex and ACP agent pills and mode pickers in MaviNewThread", () => {
    const codexHtml = render(MaviNewThread, {
      props: { onStarted: () => {}, initialAgent: "codex" },
    }).body;
    expect(codexHtml).toContain('data-testid="mavi-start-agent-pill"');
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).toContain('data-testid="mavi-start-mode-pill"');

    const acpHtml = render(MaviNewThread, {
      props: { onStarted: () => {}, initialAgent: "acp" },
    }).body;
    expect(acpHtml).toContain("ACP");
    expect(acpHtml).toContain("No launcher");
    expect(acpHtml).toContain('data-testid="mavi-start-mode-pill"');
  });
});
