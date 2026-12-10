/**
 * The Mavi page with conversations split side by side: one pane per layout
 * entry, each with its own thread, header controls that only make sense with
 * more than one pane, and the pending shared context beside its composer.
 */
import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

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

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

beforeEach(() => {
  maviStore.records = [record("a", "Map the parser"), record("b", "Speed up the tokenizer")];
  maviStore.summaries = { "mavi-a": live("mavi-a"), "mavi-b": live("mavi-b") };
  maviStore.timelines = { a: emptyThread(), b: emptyThread() };
  maviStore.sharedContext = {};
});

describe("MaviView unified master-detail rendering", () => {
  it("renders all Mavi threads in the unified left roster and the active conversation in the right detail pane", () => {
    maviStore.panes = [
      { id: "p1", key: "a" },
    ];
    maviStore.focusedPaneId = "p1";
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="agents-master-detail"');
    expect(html).toContain("Map the parser");
    expect(html).toContain("Speed up the tokenizer");
    expect(count(html, 'data-testid="mavi-pane"')).toBe(1);
    expect(count(html, 'data-testid="mavi-customize-btn"')).toBe(1);
    expect(html).not.toContain('data-testid="mavi-close-pane-btn"');
  });

  it("lists the context waiting for a thread's next message", () => {
    maviStore.sharedContext = {
      b: [{ id: "c1", fromKey: "a", fromTitle: "Map the parser", kind: "summary", text: "Tokenizer is the hot spot.", createdAt: 1 }],
    };
    const html = render(MaviSharedContextBar, { props: { threadKey: "b" } }).body;
    expect(html).toContain("Goes with your next message");
    expect(html).toContain("work summary from “Map the parser”");
    expect(html).toContain("Tokenizer is the hot spot.");
    expect(render(MaviSharedContextBar, { props: { threadKey: "a" } }).body).not.toContain("Goes with your next message");
  });
});
