/**
 * Inline recovery controls for Mavi: thread replay & dismiss banners in
 * MaviPane, and danger-toned notice primitives with Try again / Dismiss actions.
 */
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviPane from "./MaviPane.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

function makeRecord(key: string, title: string): ThreadRecord {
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

function makeLive(id: string): MaviSummary {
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

const noop = () => {};

function paneProps(threadKey: string) {
  return {
    paneId: "p1",
    threadKey,
    focused: true,
    paneCount: 1,
    onFocus: noop,
    onSplit: noop,
    onClose: noop,
    onShowChanges: noop,
    onToggleChanges: noop,
    onShowFile: noop,
    onShowTurn: noop,
    onOpenCustomize: noop,
    onRequestEnd: noop,
  };
}

beforeEach(() => {
  maviStore.records = [makeRecord("a", "Investigate replay")];
  maviStore.summaries = { "mavi-a": makeLive("mavi-a") };
  maviStore.timelines = {};
  maviStore.errors = {};
  maviStore.replayErrors = {};
  maviStore.replaying = {};
  maviStore.panes = [{ id: "p1", key: "a" }];
  maviStore.focusedPaneId = "p1";
});

describe("MaviPane inline recovery controls", () => {
  it("renders a danger gp-notice with Try again and Dismiss when initial replay fails without a timeline", () => {
    maviStore.errors = { a: "Host disconnected during replay" };
    maviStore.replayErrors = { a: true };

    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-thread-error"');
    expect(html).toContain('data-tone="danger"');
    expect(html).toContain("Host disconnected during replay");
    expect(html).toContain('data-testid="mavi-thread-retry"');
    expect(html).toContain("Try again");
    expect(html).toContain('data-testid="mavi-thread-dismiss"');
    expect(html).toContain("Dismiss");
    expect(html).not.toContain("Loading the conversation…");
  });

  it("disables Try again while replay is in flight", () => {
    maviStore.errors = { a: "Host disconnected during replay" };
    maviStore.replayErrors = { a: true };
    maviStore.replaying = { a: true };

    const html = render(MaviPane, { props: paneProps("a") }).body;
    const retryTag = html.match(/<button[^>]*data-testid="mavi-thread-retry"[^>]*>/)?.[0] ?? "";
    expect(retryTag).toContain("disabled");
  });

  it("renders Dismiss without Try again for transient send errors on a loaded thread", () => {
    maviStore.timelines = { a: emptyThread() };
    maviStore.errors = { a: "Message could not be delivered" };

    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-thread-error"');
    expect(html).toContain('data-tone="danger"');
    expect(html).toContain("Message could not be delivered");
    expect(html).toContain('data-testid="mavi-thread-dismiss"');
    expect(html).not.toContain('data-testid="mavi-thread-retry"');
  });
});
