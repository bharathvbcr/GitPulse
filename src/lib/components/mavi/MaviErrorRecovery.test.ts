/**
 * Inline error notices and recovery states across Mavi components:
 * MaviErrorNotice, MaviPane (replay, send, and queue errors), and MaviChanges.
 */
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviErrorNotice from "./MaviErrorNotice.svelte";
import MaviPane from "./MaviPane.svelte";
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

function paneProps(threadKey: string) {
  return {
    paneId: "p1",
    threadKey,
    focused: true,
    paneCount: 1,
    onFocus: () => {},
    onSplit: () => {},
    onClose: () => {},
    onShowChanges: () => {},
    onToggleChanges: () => {},
    onShowFile: () => {},
    onShowTurn: () => {},
    onOpenCustomize: () => {},
    onRequestEnd: () => {},
  };
}

beforeEach(() => {
  maviStore.records = [record("a", "Fix replay recovery")];
  maviStore.summaries = { "mavi-a": live("mavi-a") };
  maviStore.timelines = {};
  maviStore.errors = {};
  maviStore.drafts = {};
  maviStore.draftAttachments = {};
  maviStore.queues = {};
  maviStore.queuedAttachments = {};
  maviStore.sharedContext = {};
  maviStore.panes = [{ id: "p1", key: "a" }];
  maviStore.focusedPaneId = "p1";
});

describe("MaviErrorNotice", () => {
  it("renders danger gp-notice with alert role, optional retry, busy state, and dismiss button", () => {
    const html = render(MaviErrorNotice, {
      props: {
        title: "Couldn't load the conversation",
        message: "Connection reset",
        onRetry: () => {},
        onDismiss: () => {},
        testId: "sample-error",
      },
    }).body;
    expect(html).toContain('class="gp-notice');
    expect(html).toContain('data-tone="danger"');
    expect(html).toContain('role="alert"');
    expect(html).toContain("Couldn't load the conversation");
    expect(html).toContain("Connection reset");
    expect(html).toContain("Try again");
    expect(html).toContain('data-size="sm"');
    expect(html).toContain('aria-label="Dismiss"');

    const busyHtml = render(MaviErrorNotice, {
      props: {
        message: "Connection reset",
        onRetry: () => {},
        busy: true,
      },
    }).body;
    expect(busyHtml).toContain("Trying…");
    expect(busyHtml).toContain("disabled");
    expect(busyHtml).not.toContain('aria-label="Dismiss"');
  });
});

describe("MaviPane inline error recovery", () => {
  it("renders inline replay error notice instead of empty-chat fallback when timeline is unset and replay failed", () => {
    maviStore.errors = { a: { kind: "replay", message: "Host timed out" } };
    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-replay-error"');
    expect(html).toContain("Host timed out");
    expect(html).toContain("Try again");
    expect(html).toContain('aria-label="Dismiss"');
    expect(html).not.toContain("The conversation starts with your first message.");
    expect(html).not.toContain("Loading the conversation…");
  });

  it("renders pane error notice with Try again and Dismiss for retryable send errors", () => {
    maviStore.timelines = { a: emptyThread() };
    maviStore.drafts = { a: "Retry this message" };
    maviStore.errors = { a: { kind: "send", message: "Send failed" } };
    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-pane-error"');
    expect(html).toContain("Send failed");
    expect(html).toContain('data-testid="mavi-pane-error-retry"');
    expect(html).toContain('data-testid="mavi-pane-error-dismiss"');
  });

  it("renders pane error notice with Try again and Dismiss for queued send errors", () => {
    maviStore.timelines = { a: emptyThread() };
    maviStore.queues = { a: ["Queued follow-up"] };
    maviStore.errors = { a: { kind: "queue", message: "Turn still running" } };
    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-pane-error"');
    expect(html).toContain("Turn still running");
    expect(html).toContain('data-testid="mavi-pane-error-retry"');
    expect(html).toContain('data-testid="mavi-pane-error-dismiss"');
  });

  it("omits Try again when a send error has no unsent draft, while keeping Dismiss", () => {
    maviStore.timelines = { a: emptyThread() };
    maviStore.errors = { a: { kind: "send", message: "Old send failure" } };
    const html = render(MaviPane, { props: paneProps("a") }).body;
    expect(html).toContain('data-testid="mavi-pane-error"');
    expect(html).toContain("Old send failure");
    expect(html).not.toContain('data-testid="mavi-pane-error-retry"');
    expect(html).toContain('data-testid="mavi-pane-error-dismiss"');
  });
});
