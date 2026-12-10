/**
 * The Mavi page with conversations split side by side: one pane per layout
 * entry, each with its own thread, header controls that only make sense with
 * more than one pane, and the pending shared context beside its composer.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

const here = dirname(fileURLToPath(import.meta.url));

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
  maviStore.errors = {};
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

  it("renders a Dismiss button on thread error banners and removes it after clearError", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
    maviStore.errors = { a: "host pipe closed" };

    let html = render(MaviView).body;
    expect(html).toContain("host pipe closed");
    expect(html).toContain(">Dismiss</button>");

    maviStore.clearError("a");
    html = render(MaviView).body;
    expect(html).not.toContain("host pipe closed");
  });

  it("wires Try again retry controls for host startup errors and unattributed diff load errors", () => {
    const viewSource = readFileSync(join(here, "MaviView.svelte"), "utf8");
    expect(viewSource).toContain("async function retryInit()");
    expect(viewSource).toContain("onclick={() => void retryInit()}");
    expect(viewSource).toContain(">Try again</button>");

    const changesSource = readFileSync(join(here, "MaviChanges.svelte"), "utf8");
    expect(changesSource).toContain("async function loadPatch(change: FileChange, force = false)");
    expect(changesSource).toContain("onclick={() => void loadPatch(change, true)}");
    expect(changesSource).toContain(">Try again</button>");
  });
});
