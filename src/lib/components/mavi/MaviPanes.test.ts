/**
 * The Mavi page with conversations split side by side: one pane per layout
 * entry, each with its own thread, header controls that only make sense with
 * more than one pane, and the pending shared context beside its composer.
 */
import { afterEach, describe, expect, it, beforeEach, vi } from "vitest";
import { render } from "svelte/server";
import { get, writable } from "svelte/store";
import MaviView from "./MaviView.svelte";
import MaviModePicker from "./MaviModePicker.svelte";
import MaviSharedContextBar from "./MaviSharedContextBar.svelte";
import { harnessStore, type HarnessState } from "../../stores/harnessStore";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread, applyLine } from "../../mavi/reduce";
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
    reconnecting: false,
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

  it("renders the docked status strip above the composer with wait phase and running foreground tool and no duplicate timeline working chip", () => {
    const t0 = Date.now() - 10_000;
    const thread = emptyThread();
    applyLine(thread, JSON.stringify({ type: "mavi_user", text: "Run tests", turn: 1, at: t0 }), 1, t0);
    applyLine(
      thread,
      JSON.stringify({
        type: "assistant",
        message: {
          id: "m1",
          role: "assistant",
          content: [{ type: "tool_use", id: "tool-bash", name: "Bash", input: { command: "bun test" } }],
        },
      }),
      2,
      t0 + 1_000,
    );
    applyLine(thread, JSON.stringify({ type: "system", subtype: "status", status: "compacting" }), 3, t0 + 2_000);

    maviStore.summaries["mavi-a"] = { ...live("mavi-a"), phase: "working" };
    maviStore.timelines = { a: thread, b: emptyThread() };
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";

    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-progress-strip"');
    expect(html).toContain('role="status"');
    expect(html).toContain('aria-live="polite"');
    expect(html).toContain("Compacting context");
    expect(html).toContain('data-running-kind="tool"');
    expect(html).toContain("Bash: bun test");
    expect(html).not.toContain("Working…");
  });
});

describe("Mavi governance visibility", () => {
  const NOW = Date.parse("2026-12-09T12:00:00Z");

  afterEach(() => {
    vi.restoreAllMocks();
  });

  function mockHarness(overrides: Partial<HarnessState>) {
    const state = writable({ ...get(harnessStore), grantClock: NOW, ...overrides });
    vi.spyOn(harnessStore, "subscribe").mockImplementation(state.subscribe);
  }

  it("renders a compact governance warning strip in MaviPane header when Manvi is non-strict or has active grants", () => {
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";

    mockHarness({
      harness: { available: true, binary: "manvi", protocol: 1, posture: "strict", ops: [], error: "", error_code: "" },
      grants: { available: true, path: "/repo/.devcouncil/grants.jsonl", grants: [], error: "" },
    });
    expect(render(MaviView).body).not.toContain('data-testid="mavi-governance-indicator"');

    vi.restoreAllMocks();
    mockHarness({
      harness: { available: true, binary: "manvi", protocol: 1, posture: "host", ops: [], error: "", error_code: "" },
      grants: {
        available: true,
        path: "/repo/.devcouncil/grants.jsonl",
        grants: [
          {
            id: "g-1",
            grantor: { authority: "human", id: "op" },
            reason: "waiver",
            scope: { task_id: "", rules: ["plan-scope"], paths: ["src/a.ts"], once: false },
            issued_at: "2026-12-09T11:00:00Z",
            expires_at: "2026-12-09T13:00:00Z",
            consumed: false,
          },
        ],
        error: "",
      },
    });
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-governance-indicator"');
    expect(html).toContain(">Host<");
    expect(html).toContain("1 grant");
  });

  it("displays read-only Manvi posture, degraded checks, and grant summary in MaviModePicker popover footer", () => {
    mockHarness({
      harness: { available: true, binary: "manvi", protocol: 1, posture: "dev", ops: [], error: "", error_code: "" },
      lastVerdict: {
        status: "degraded",
        checked: true,
        target: "git commit",
        rule: "",
        severity: "",
        reason: "",
        demoted: "",
        grant_id: "",
        granted_by: "",
        widened: "",
        degraded: ["secrets-scan"],
        task_id: "",
        detail: "",
        detail_code: "",
      },
      grants: {
        available: true,
        path: "/repo/.devcouncil/grants.jsonl",
        grants: [],
        error: "line 1: refused",
      },
    });
    const html = render(MaviModePicker, {
      props: { mode: "ask", open: true, onSelect: () => {} },
    }).body;
    expect(html).toContain('data-testid="mavi-mode-policy-footer"');
    expect(html).toContain("Manvi policy gate");
    expect(html).toContain(">Dev<");
    expect(html).toContain("Soft rules advisory (hard rules still apply)");
    expect(html).toContain("Degraded: secrets-scan");
    expect(html).toContain("Grant ledger has refused entries");
    expect(html).toContain("Thread mode controls agent prompts; Manvi policy gates apply independently.");
  });
});
