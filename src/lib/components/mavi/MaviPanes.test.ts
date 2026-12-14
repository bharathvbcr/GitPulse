/**
 * The Mavi page with conversations split side by side: one pane per layout
 * entry, each with its own thread, header controls that only make sense with
 * more than one pane, and the pending shared context beside its composer.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import { collectPendingTriageItems, selectNextPendingItem } from "../../mavi/triageRouting";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary, ToolItem } from "../../mavi/types";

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

  it("hides the cross-pane triage bar when zero pending requests exist and shows it when any pane has an open approval or question", () => {
    maviStore.panes = [
      { id: "p1", key: "a" },
      { id: "p2", key: "b" },
    ];
    maviStore.focusedPaneId = "p2";

    // Zero pending items -> triage bar hidden.
    const cleanHtml = render(MaviView).body;
    expect(cleanHtml).not.toContain('data-testid="mavi-triage-bar"');

    // Add an open MaviQuestion to pane 1 (a) and an open MaviApproval to pane 2 (b).
    const questionItem: ToolItem = {
      kind: "tool",
      id: "tool-q1",
      turn: 1,
      name: "AskUserQuestion",
      input: {
        questions: [
          {
            question: "How should macro nodes be traversed?",
            header: "Traversal",
            options: [{ label: "Inline", description: "Include expanded edges" }],
            multiSelect: false,
          },
        ],
      },
      partialInput: "",
      status: "running",
      result: "",
      patch: null,
      parentId: null,
      approval: { requestId: "req-q1", state: "open", reason: null },
      background: false,
      startedAt: null,
    };
    const approvalItem: ToolItem = {
      kind: "tool",
      id: "tool-a1",
      turn: 1,
      name: "WebFetch",
      input: { url: "https://example.com" },
      partialInput: "",
      status: "running",
      result: "",
      patch: null,
      parentId: null,
      approval: { requestId: "req-a1", state: "open", reason: null },
      background: false,
      startedAt: null,
    };
    const threadA = emptyThread();
    threadA.items.push(questionItem);
    const threadB = emptyThread();
    threadB.items.push(approvalItem);
    maviStore.timelines = { a: threadA, b: threadB };

    const triageHtml = render(MaviView).body;
    expect(triageHtml).toContain('data-testid="mavi-triage-bar"');
    expect(triageHtml).toContain("2 pending across panes");
    expect(triageHtml).toContain("Map the parser");
    expect(triageHtml).toContain("Question");
    expect(triageHtml).toContain("Speed up the tokenizer");
    expect(triageHtml).toContain("Approval");
    expect(triageHtml).toContain('data-testid="mavi-triage-next"');
    expect(triageHtml.indexOf('data-testid="mavi-triage-bar"')).toBeLessThan(
      triageHtml.indexOf('data-testid="mavi-pane-row"'),
    );

    // Cross-pane jumping prefers an unfocused pane first, then cycles cleanly.
    const items = collectPendingTriageItems(
      [...maviStore.panes, { id: "p3", key: null }, { id: "p4", key: "missing" }],
      maviStore.timelines,
      maviStore.records,
    );
    expect(items).toHaveLength(2);
    const firstJump = selectNextPendingItem(items, "p2", "req-stale");
    expect(firstJump?.paneId).toBe("p1");
    expect(firstJump?.requestId).toBe("req-q1");
    const secondJump = selectNextPendingItem(items, "p1", firstJump?.requestId ?? null);
    expect(secondJump?.paneId).toBe("p2");
    expect(secondJump?.requestId).toBe("req-a1");
    const wrapJump = selectNextPendingItem(items, "p2", secondJump?.requestId ?? null);
    expect(wrapJump?.paneId).toBe("p1");
    expect(selectNextPendingItem([], "p1", null)).toBeNull();
    expect(selectNextPendingItem([items[1]!], "p2", null)?.requestId).toBe("req-a1");
    expect(selectNextPendingItem(items, null, null)?.requestId).toBe("req-q1");
  });

  it("gates mavi.approve and mavi.deny in App.svelte on repository surface, mavi tab, and terminal overlay", () => {
    const appSource = readFileSync(new URL("../../../App.svelte", import.meta.url), "utf8");
    const approveBlock = appSource.slice(
      appSource.indexOf('case "mavi.approve":'),
      appSource.indexOf('case "diff.next_file":'),
    );
    expect(approveBlock).toContain('$interfaceStore.globalSurface === "repository"');
    expect(approveBlock).toContain('$repoStore.activeTab === "mavi"');
    expect(approveBlock).toContain("!viewCoveredByTerminal");
    expect(approveBlock).toContain("No active Mavi permission request.");
  });
});
