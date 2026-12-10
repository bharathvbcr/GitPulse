/**
 * Inline error formatting, Skeleton loading states, and recovery controls
 * across MaviView, MaviPane, and MaviChanges.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviPane from "./MaviPane.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary, ThreadState } from "../../mavi/types";

const here = dirname(fileURLToPath(import.meta.url));

function makeRecord(key: string, title = "Fix tests"): ThreadRecord {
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
    turns: 1,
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

beforeEach(() => {
  maviStore.records = [makeRecord("t1")];
  maviStore.summaries = { "mavi-t1": makeLive("mavi-t1") };
  maviStore.timelines = { t1: emptyThread() };
  maviStore.errors = {};
  maviStore.errorKinds = {};
  maviStore.panes = [{ id: "p1", key: "t1" }];
  maviStore.focusedPaneId = "p1";
});

describe("MaviPane loading and error recovery", () => {
  it("renders Skeleton pane-shell while replaying a thread instead of bare loading text", () => {
    maviStore.timelines = {};
    const html = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "t1",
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
      },
    }).body;
    expect(html).toContain('data-testid="mavi-pane-loading"');
    expect(html).toContain('aria-busy="true"');
    expect(html).not.toContain("Loading the conversation");
  });

  it("renders describeFailure copy with Try again and Dismiss controls on thread errors", () => {
    maviStore.errors = { t1: "Host connection reset\nstack line 2" };
    maviStore.errorKinds = { t1: "replay" };
    const html = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "t1",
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
      },
    }).body;
    expect(html).toContain('data-testid="mavi-thread-error"');
    expect(html).toContain("Couldn't load this thread.");
    expect(html).toContain("Host connection reset stack line 2");
    expect(html).toContain('data-testid="mavi-thread-error-retry"');
    expect(html).toContain("Try again");
    expect(html).toContain('data-testid="mavi-thread-error-dismiss"');
    expect(html).toContain("Dismiss");
  });
});

describe("MaviChanges loading skeleton and diff retry", () => {
  it("renders Skeleton diff-hunks when an unattributed file is opened and loading", () => {
    const thread: ThreadState = {
      ...emptyThread(),
      turn: 1,
      turnFiles: {
        1: {
          available: true,
          partial: false,
          reason: null,
          moved: [{ path: "src/generated.ts", code: " M" }],
        },
      },
    };
    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/repo/t1",
        sessionId: "mavi-t1",
        focus: "src/generated.ts",
        onHide: noop,
      },
    }).body;
    expect(html).toContain('aria-busy="true"');
    expect(html).not.toContain("Reading the change");
  });

  it("wires MaviView and MaviChanges error banners to describeFailure, reportPanelError, and Try again", () => {
    const viewSrc = readFileSync(join(here, "MaviView.svelte"), "utf8");
    expect(viewSrc).toContain('reportPanelError("mavi"');
    expect(viewSrc).toContain('describeFailure({ verb: "reach", object: "Mavi\'s host" }');
    expect(viewSrc).toContain('data-testid="mavi-init-retry"');
    expect(viewSrc).toContain("maviStore.init()");

    const changesSrc = readFileSync(join(here, "MaviChanges.svelte"), "utf8");
    expect(changesSrc).toContain('reportPanelError("mavi"');
    expect(changesSrc).toContain('describeFailure({ verb: "load", object: "this diff" }');
    expect(changesSrc).toContain('data-testid="mavi-change-diff-retry"');
    expect(changesSrc).toContain('variant="diff-hunks"');
  });
});
