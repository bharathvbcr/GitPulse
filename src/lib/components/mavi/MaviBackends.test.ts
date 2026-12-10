import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviPane from "./MaviPane.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import { canContinueInTerminal } from "../../mavi/handoff";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviBackend, MaviSummary } from "../../mavi/types";

function makeRecord(key: string, backend: MaviBackend, extra: Partial<ThreadRecord> = {}): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title: `Thread ${key}`,
    target: { kind: "local", root: `/repo/${key}` },
    mode: "ask",
    model: null,
    backend,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
    ...extra,
  };
}

function makeSummary(id: string, backend: MaviBackend, extra: Partial<MaviSummary> = {}): MaviSummary {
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
    ...extra,
  } as MaviSummary;
}

beforeEach(() => {
  maviStore.records = [];
  maviStore.summaries = {};
  maviStore.timelines = {};
  maviStore.sharedContext = {};
  maviStore.panes = [{ id: "p1", key: null }];
  maviStore.focusedPaneId = "p1";
});

describe("Mavi multi-backend UI", () => {
  it("enables MaviModePicker for codex and acp on MaviNewThread, shows local-only hint, and hides mode picker for agy", () => {
    const codexHtml = render(MaviNewThread, {
      props: {
        initialAgent: "codex",
        onStarted: () => {},
      },
    }).body;
    expect(codexHtml).toContain('data-testid="mavi-start-mode-pill"');
    expect(codexHtml).toContain('data-testid="mavi-local-only-hint"');
    expect(codexHtml).toContain("Codex");

    const acpHtml = render(MaviNewThread, {
      props: {
        initialAgent: "acp:opencode",
        onStarted: () => {},
      },
    }).body;
    expect(acpHtml).toContain('data-testid="mavi-start-mode-pill"');
    expect(acpHtml).toContain('data-testid="mavi-local-only-hint"');
    expect(acpHtml).toContain("opencode");

    const agyHtml = render(MaviNewThread, {
      props: {
        initialAgent: "agy",
        onStarted: () => {},
      },
    }).body;
    expect(agyHtml).not.toContain('data-testid="mavi-start-mode-pill"');
    expect(agyHtml).toContain("Antigravity");
  });

  it("shows backend tags in MaviRail for Claude, Codex, and ACP threads", () => {
    maviStore.records = [
      makeRecord("c", "claude", { title: "Claude task" }),
      makeRecord("x", "codex", { title: "Codex task" }),
      makeRecord("a", "acp", { title: "ACP task", launcherId: "opencode" }),
    ];
    maviStore.summaries = {
      "mavi-c": makeSummary("mavi-c", "claude"),
      "mavi-x": makeSummary("mavi-x", "codex"),
      "mavi-a": makeSummary("mavi-a", "acp"),
    };
    const html = render(MaviRail, {
      props: {
        onOpen: () => {},
        onNew: () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-rail-backend"');
    expect(html).toContain(">Claude<");
    expect(html).toContain(">Codex<");
    expect(html).toContain(">ACP<");
    expect(html).toContain('title="ACP · opencode"');
  });

  it("shows the active backend badge in MaviPane header and disables live mode switching for non-Claude threads", () => {
    const noop = () => {};
    const codexRec = makeRecord("x", "codex", { title: "Codex refactor" });
    maviStore.records = [codexRec];
    maviStore.summaries = { "mavi-x": makeSummary("mavi-x", "codex") };
    maviStore.timelines = { x: emptyThread() };
    maviStore.panes = [{ id: "p1", key: "x" }];

    const codexPane = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "x",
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
    expect(codexPane).toContain('data-testid="mavi-header-backend"');
    expect(codexPane).toContain("Codex");
    expect(codexPane).toContain("cannot change mode while running");

    // Claude thread keeps live mode switching enabled
    const claudeRec = makeRecord("c", "claude", { title: "Claude refactor" });
    maviStore.records = [claudeRec];
    maviStore.summaries = { "mavi-c": makeSummary("mavi-c", "claude") };
    maviStore.timelines = { c: emptyThread() };
    maviStore.panes = [{ id: "p1", key: "c" }];

    const claudePane = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "c",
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
    expect(claudePane).toContain('data-testid="mavi-header-backend"');
    expect(claudePane).toContain("Claude Code");
    expect(claudePane).not.toContain("cannot change mode while running");
  });

  it("restricts terminal handoff to Claude Code threads", () => {
    expect(canContinueInTerminal(makeRecord("x", "codex", { conversationId: "thr-codex-99" }))).toEqual({
      ok: false,
      reason: "Continue in terminal is available only for Claude Code threads.",
    });
    expect(canContinueInTerminal(makeRecord("a", "acp", { launcherId: "opencode", conversationId: "acp-1" }))).toEqual({
      ok: false,
      reason: "Continue in terminal is available only for Claude Code threads.",
    });
  });
});
