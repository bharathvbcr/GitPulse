/**
 * The Mavi page with conversations split side by side: one pane per layout
 * entry, each with its own thread, header controls that only make sense with
 * more than one pane, and the pending shared context beside its composer.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviQuestion from "./MaviQuestion.svelte";
import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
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

  it("forwards pane focus into MaviTimeline and MaviApproval without adding shortcuts to MaviQuestion", () => {
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
    const questionSource = readFileSync(new URL("./MaviQuestion.svelte", import.meta.url), "utf8");

    expect(paneSource).toMatch(/<MaviTimeline[\s\S]*\{focused\}/);
    expect(timelineSource).toContain("focused = true");
    expect(timelineSource).toMatch(/<MaviApproval[\s\S]*canHandleShortcuts=\{focused\}/);
    expect(questionSource).not.toContain("KEYMAP_ACTION_EVENT");
  });

  it("observes and reviews open MaviQuestion cards while ignoring answered or declined ones", () => {
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain(
      `const OPEN_PROMPT_REQUEST_SELECTOR = '.mavi-approval[data-request], .mavi-question[data-state="open"][data-request]';`,
    );
    expect(paneSource).toContain(
      `const OPEN_PROMPT_FALLBACK_SELECTOR = '.mavi-approval, .mavi-question[data-state="open"]';`,
    );
    expect(paneSource).toContain("querySelectorAll<HTMLElement>(OPEN_PROMPT_REQUEST_SELECTOR)");
    expect(paneSource).toContain("querySelector<HTMLElement>(OPEN_PROMPT_FALLBACK_SELECTOR)");

    const makeQuestion = (state: "open" | "allowed" | "denied", status: "running" | "ok" | "denied"): ToolItem => ({
      kind: "tool",
      id: `q-${state}`,
      turn: 1,
      name: "AskUserQuestion",
      input: {
        questions: [
          {
            question: "Which runner should we use?",
            options: [{ label: "Vitest" }, { label: "Bun" }],
          },
        ],
      },
      partialInput: "",
      status,
      result: status === "ok" ? "Vitest" : "",
      patch: null,
      parentId: null,
      approval: { requestId: `req-${state}`, state, reason: null },
      background: false,
      startedAt: null,
    });

    const openHtml = render(MaviQuestion, {
      props: {
        tool: makeQuestion("open", "running"),
        onSubmit: async () => {},
        onDecline: async () => {},
      },
    }).body;
    expect(openHtml).toContain('class="mavi-question');
    expect(openHtml).toContain('data-state="open"');
    expect(openHtml).toContain('data-request="req-open"');

    const answeredHtml = render(MaviQuestion, {
      props: { tool: makeQuestion("allowed", "ok") },
    }).body;
    expect(answeredHtml).toContain('data-state="answered"');
    expect(answeredHtml).not.toContain('data-state="open"');

    const declinedHtml = render(MaviQuestion, {
      props: { tool: makeQuestion("denied", "denied") },
    }).body;
    expect(declinedHtml).toContain('data-state="declined"');
    expect(declinedHtml).not.toContain('data-state="open"');
  });
});
