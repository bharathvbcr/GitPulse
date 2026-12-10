import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviView from "./MaviView.svelte";
import MaviRecoveryBar from "./MaviRecoveryBar.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { maviStore } from "../../mavi/store.svelte";
import {
  HOST_RECOVERY_ID,
  diffRecoveryId,
  maviRecovery,
  replayRecoveryId,
  sendRecoveryId,
} from "../../mavi/recovery.svelte";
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

beforeEach(() => {
  maviRecovery.reset();
  maviStore.records = [record("a", "Map the parser"), record("b", "Speed up the tokenizer")];
  maviStore.summaries = { "mavi-a": live("mavi-a"), "mavi-b": live("mavi-b") };
  maviStore.timelines = { a: emptyThread(), b: emptyThread() };
  maviStore.errors = {};
  maviStore.loadingTimelines = {};
  maviStore.panes = [
    { id: "p1", key: "a" },
    { id: "p2", key: "b" },
  ];
  maviStore.focusedPaneId = "p1";
});

afterEach(() => {
  maviRecovery.reset();
});

describe("MaviRecoveryBar and recovery UI surfaces", () => {
  it("renders nothing when no recovery issues exist", () => {
    const html = render(MaviRecoveryBar).body;
    expect(html).not.toContain('data-testid="mavi-recovery-bar"');
  });

  it("consolidates multiple issues into one top bar with count, Retry all, Dismiss all, and expandable tray", () => {
    maviRecovery.report({
      id: HOST_RECOVERY_ID,
      scope: "host",
      label: "Mavi host",
      message: "Connection refused",
      retry: () => {},
    });
    maviRecovery.report({
      id: replayRecoveryId("a"),
      scope: "replay",
      label: "Map the parser",
      message: "Transcript timeout",
      threadKey: "a",
      retry: () => {},
    });
    maviRecovery.report({
      id: sendRecoveryId("b"),
      scope: "send",
      label: "Speed up the tokenizer",
      message: "Turn rejected",
      threadKey: "b",
    });

    const collapsed = render(MaviRecoveryBar).body;
    expect(collapsed).toContain('data-testid="mavi-recovery-bar"');
    expect(collapsed).toContain('data-tone="danger"');
    expect(collapsed).toContain("Try all again");
    expect(collapsed).toContain("Dismiss all");
    expect(collapsed).toContain('data-testid="mavi-recovery-count"');
    expect(collapsed).not.toContain('data-testid="mavi-recovery-tray"');

    const expanded = render(MaviRecoveryBar, { props: { expanded: true } }).body;
    expect(expanded).toContain('data-testid="mavi-recovery-tray"');
    expect(expanded).toContain("Mavi host");
    expect(expanded).toContain("Map the parser");
    expect(expanded).toContain("Speed up the tokenizer");
    expect(expanded).toContain("Try again");
    expect(expanded).toContain("Dismiss");
    // Host and replay are retryable; send is not
    expect(expanded.split('data-testid="mavi-recovery-retry-item"').length - 1).toBe(2);
    expect(expanded.split('data-testid="mavi-recovery-dismiss-item"').length - 1).toBe(3);
  });

  it("shows neutral replay-unavailable state with Retry load instead of empty-chat message when replay fails", () => {
    delete maviStore.timelines.a;
    maviRecovery.report({
      id: replayRecoveryId("a"),
      scope: "replay",
      label: "Map the parser",
      message: "Host socket closed",
      threadKey: "a",
      retry: () => {},
    });

    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-recovery-bar"');
    expect(html).toContain('data-testid="mavi-replay-unavailable"');
    expect(html).toContain("Try again");
    // Pane a failed replay so it must not show the empty-chat message; pane b has an empty loaded timeline
    expect(html.split("The conversation starts with your first message.").length - 1).toBe(1);
    // Only one consolidated recovery bar for the workspace
    expect(html.split('data-testid="mavi-recovery-bar"').length - 1).toBe(1);
  });

  it("shows compact inline fallback with Retry button in MaviChanges when a diff fails", () => {
    const thread = emptyThread();
    thread.turn = 1;
    thread.turnFiles[1] = {
      available: true,
      partial: false,
      reason: null,
      moved: [{ path: "src/app.ts", code: "M" }],
    };

    maviRecovery.report({
      id: diffRecoveryId("mavi-a", "src/app.ts"),
      scope: "diff",
      label: "src/app.ts",
      message: "git diff timed out",
      threadKey: "a",
      sessionId: "mavi-a",
      retry: () => {},
    });

    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/repo/a",
        threadKey: "a",
        sessionId: "mavi-a",
        focus: "src/app.ts",
        onHide: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-diff-error"');
    expect(html).toContain("git diff timed out");
    expect(html).toContain('data-testid="mavi-diff-retry-btn"');
    expect(html).toContain("Try again");
  });
});
