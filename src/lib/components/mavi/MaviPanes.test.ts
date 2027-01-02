// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import { applyLine, emptyThread } from "../../mavi/reduce";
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
    effort: null,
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
    thread_key: null,
    parent_key: null,
    launcher_id: null,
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
  maviStore.errors = {};
  maviStore.replayErrors = {};
});

describe("a pane's errors", () => {
  it("offers to load a conversation again, without calling it empty or taking the composer away", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    maviStore.replayErrors = { a: "The host is busy." };
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-replay-error"');
    expect(html).toContain("The host is busy.");
    expect(html).toContain("Try again");
    expect(html).toContain("Earlier messages in this conversation couldn't be loaded.");
    expect(html).not.toContain("The conversation starts with your first message.");
    expect(html).toContain("<textarea");
  });

  it("can be dismissed when they are about a message", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    maviStore.errors = { a: "The agent has ended." };
    const html = render(MaviView).body;
    expect(html).toMatch(/data-testid="mavi-pane-error"[\s\S]*?The agent has ended\.[\s\S]*?aria-label="Dismiss"/);
    expect(html).not.toContain('data-testid="mavi-replay-error"');
  });
});

describe("a turn that waits", () => {
  it("says so beside a running call, and how long the call has run", () => {
    const thread = emptyThread();
    const at = Date.now() - 65_000;
    applyLine(thread, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }), 1, at);
    applyLine(
      thread,
      JSON.stringify({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "t", name: "Bash", input: { command: "make" } }] } }),
      2,
      at,
    );
    maviStore.timelines = { a: thread };
    maviStore.summaries = { "mavi-a": { ...live("mavi-a"), phase: "working" } };
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    let html = render(MaviView).body;
    expect(html).not.toContain('data-testid="mavi-working"');
    expect(html).toMatch(/Bash: make<\/span>[\s\S]{0,80}>1m 0\ds</);

    applyLine(thread, JSON.stringify({ type: "system", subtype: "status", status: "compacting" }));
    html = render(MaviView).body;
    expect(html).toMatch(/data-testid="mavi-working"[\s\S]*?Compacting the conversation…[\s\S]*?aria-hidden="true">1m 0\ds</);
  });
});

describe("the agent's plan", () => {
  it("lists what is next above the composer, and offers the whole list", () => {
    const thread = emptyThread();
    const entries = Array.from({ length: 8 }, (_, i) => ({ content: `Step ${i + 1}`, status: i < 2 ? "completed" : i === 2 ? "in_progress" : "pending" }));
    applyLine(thread, JSON.stringify({ type: "mavi_acp_plan", entries }));
    maviStore.timelines = { a: thread };
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    const html = render(MaviView).body;
    expect(html).toContain("Plan: 2 of 8 steps done");
    expect(html).not.toContain(">Step 2<");
    expect(html).toMatch(/aria-label="In progress"[\s\S]*?>Step 3</);
    expect(html).toContain(">Step 7<");
    expect(html).not.toContain(">Step 8<");
    expect(html).toContain("Show all 8 steps");
    // Nothing runs, so nothing says it does.
    expect(html).not.toContain('aria-label="Running now"');
  });
});

describe("MaviView split panes", () => {
  it("renders one conversation per pane, each with its own thread, and close buttons once split", () => {
    maviStore.panes = [
      { id: "p1", key: "a" },
      { id: "p2", key: "b" },
    ];
    maviStore.focusedPaneId = "p2";
    const html = render(MaviView).body;
    expect(count(html, 'data-testid="mavi-pane"')).toBe(2);
    expect(html).toContain("Conversation: Map the parser");
    expect(html).toContain("Conversation: Speed up the tokenizer");
    expect(count(html, 'data-testid="mavi-close-pane-btn"')).toBe(2);
    expect(count(html, 'data-testid="mavi-split-btn"')).toBe(2);
    expect(count(html, 'data-testid="mavi-share-context-btn"')).toBe(2);
    // One customize popover for the page, in the rightmost pane.
    expect(count(html, 'data-testid="mavi-customize-btn"')).toBe(1);
    expect(count(html, 'data-pane-focused="true"')).toBe(1);
  });

  it("has no close button with a single pane, and no split once the page is full", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    let html = render(MaviView).body;
    expect(count(html, 'data-testid="mavi-pane"')).toBe(1);
    expect(html).not.toContain('data-testid="mavi-close-pane-btn"');

    maviStore.panes = [
      { id: "p1", key: "a" },
      { id: "p2", key: "b" },
      { id: "p3", key: null },
      { id: "p4", key: null },
    ];
    html = render(MaviView).body;
    expect(count(html, 'data-testid="mavi-pane"')).toBe(4);
    expect(count(html, 'data-testid="mavi-split-btn"')).toBe(4);
    expect(html.match(/data-testid="mavi-split-btn"[^>]*disabled/g) ?? html.match(/disabled[^>]*data-testid="mavi-split-btn"/g)).toHaveLength(4);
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

  it("renders a read-only availability notice for stopped threads without a transcript and a find button", () => {
    maviStore.records = [
      {
        ...record("stopped", "Old thread"),
        sessionId: null,
        conversationId: "0d235a3d-03cf-44a9-ad04-effb59321456",
      },
    ];
    maviStore.summaries = {};
    maviStore.timelines = { stopped: emptyThread() };
    maviStore.historyStatus = { stopped: { status: "absent", reason: "Claude Code saved no conversation with this id." } };
    maviStore.panes = [{ id: "p1", key: "stopped" }];
    maviStore.focusedPaneId = "p1";

    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-empty-readonly"');
    expect(html).toContain("Claude Code saved no conversation with this id.");
    expect(html).not.toContain("The conversation starts with your first message.");
    expect(html).toContain('data-testid="mavi-find-btn"');
  });

  it("renders the MCP status pill with health tone reflecting connected, needs-auth, and failed servers", () => {
    const thread = emptyThread();
    applyLine(
      thread,
      JSON.stringify({
        type: "system",
        subtype: "init",
        mcp_servers: [
          { name: "github", status: "connected" },
          { name: "linear", status: "needs-auth" },
        ],
      }),
    );
    maviStore.timelines = { a: thread };
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";

    let html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-mcp-pill"');
    expect(html).toContain('data-mcp-tone="warn"');

    applyLine(
      thread,
      JSON.stringify({
        type: "mavi_mcp_update",
        mcp_servers: [
          { name: "github", status: "connected" },
          { name: "linear", status: "failed", error: "connection refused" },
        ],
      }),
    );
    html = render(MaviView).body;
    expect(html).toContain('data-mcp-tone="danger"');
  });
});
