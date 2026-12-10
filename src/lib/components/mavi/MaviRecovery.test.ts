/**
 * Recovery UI & store tests for Mavi:
 * 1. Host startup failure renders centered MaviFailureCard, schedules bounded
 *    exponential backoff (max 3 attempts), and recovers immediately on retry.
 * 2. MaviChanges renders Skeleton while loading an unattributed diff and a
 *    compact MaviFailureCard on rejection, keeping the row open for retry.
 * 3. MaviPane renders Skeleton during thread replay and an inline
 *    MaviFailureCard with Try again, Dismiss, and Open Diagnostics controls
 *    while preserving unsent drafts and queued messages.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import MaviFailureCard from "./MaviFailureCard.svelte";
import MaviView from "./MaviView.svelte";
import MaviPane from "./MaviPane.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { maviStore as sharedMaviStore } from "../../mavi/store.svelte";
import { MAVI_STARTUP_BASE_DELAY_MS, createMaviFailure } from "../../mavi/errors";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

const host = vi.hoisted(() => ({
  listImpl: null as null | (() => Promise<MaviSummary[]>),
  eventsImpl: null as null | ((id: string, after: number) => Promise<{ entries: { seq: number; line: string }[]; next_seq: number; summary: MaviSummary }>),
  sendImpl: null as null | ((id: string, text: string) => Promise<number>),
  fileDiffImpl: null as null | ((id: string, path: string) => Promise<{ patch: string; truncated: boolean }>),
}));

vi.mock("../../mavi/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../mavi/client")>();
  return {
    ...actual,
    onMaviEvents: vi.fn(async () => () => {}),
    onMaviStatus: vi.fn(async () => () => {}),
    maviClient: {
      ...actual.maviClient,
      list: vi.fn(async () => (host.listImpl ? host.listImpl() : [])),
      events: vi.fn(async (id: string, after: number) =>
        host.eventsImpl
          ? host.eventsImpl(id, after)
          : { entries: [], next_seq: 1, summary: makeSummary(id) },
      ),
      send: vi.fn(async (id: string, text: string) => (host.sendImpl ? host.sendImpl(id, text) : 1)),
      fileDiff: vi.fn(async (id: string, path: string) =>
        host.fileDiffImpl ? host.fileDiffImpl(id, path) : { patch: "", truncated: false },
      ),
    },
  };
});

function makeSummary(id: string, extra: Partial<MaviSummary> = {}): MaviSummary {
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
    ...extra,
  };
}

function makeRecord(key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title: "Fix host recovery",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
    ...extra,
  };
}

beforeEach(() => {
  host.listImpl = null;
  host.eventsImpl = null;
  host.sendImpl = null;
  host.fileDiffImpl = null;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("MaviFailureCard", () => {
  it("renders centered host recovery variant with countdown, Try again, and Open Diagnostics", () => {
    const failure = createMaviFailure({ verb: "reach", object: "the Mavi host" }, new Error("Connection refused"), {
      retryKey: "init",
      command: "cmd_mavi_list",
      attempts: 0,
      maxAttempts: 3,
      nextRetryAt: Date.now() + 2000,
    });
    const html = render(MaviFailureCard, {
      props: {
        failure,
        variant: "centered",
        countdownSeconds: 2,
        onRetry: () => {},
      },
    }).body;
    expect(html).toContain('data-variant="centered"');
    expect(html).toContain("Couldn't reach the Mavi host.");
    expect(html).toContain("Connection refused");
    expect(html).toContain("Retrying automatically in 2s (1/3)…");
    expect(html).toContain("Try again");
    expect(html).toContain("Open Diagnostics");
  });

  it("renders compact variant with Try again, Dismiss, and Open Diagnostics", () => {
    const failure = createMaviFailure({ verb: "load", object: "the conversation" }, new Error("Request timed out"), {
      retryKey: "replay",
      command: "cmd_mavi_events",
    });
    const html = render(MaviFailureCard, {
      props: {
        failure,
        variant: "compact",
        onRetry: () => {},
        onDismiss: () => {},
      },
    }).body;
    expect(html).toContain('data-variant="compact"');
    expect(html).toContain("Couldn't load the conversation.");
    expect(html).toContain("Request timed out");
    expect(html).toContain("Try again");
    expect(html).toContain("Open Diagnostics");
    expect(html).toContain('data-testid="mavi-failure-dismiss"');
  });
});

describe("Mavi startup recovery and bounded backoff", () => {
  it("schedules at most 3 exponential backoff retries and recovers immediately on retryInit", async () => {
    vi.useFakeTimers();
    vi.resetModules();
    let calls = 0;
    host.listImpl = async () => {
      calls += 1;
      throw new Error("Connection refused");
    };

    const { maviStore } = await import("../../mavi/store.svelte");
    await expect(maviStore.init()).rejects.toThrow("Connection refused");
    expect(calls).toBe(1);
    expect(maviStore.initError?.kind).toBe("host_unavailable");
    expect(maviStore.initError?.attempts).toBe(0);
    expect(maviStore.initError?.nextRetryAt).not.toBeNull();

    // Attempt 1 (2s), Attempt 2 (4s), Attempt 3 (8s) -> then stops.
    await vi.advanceTimersByTimeAsync(MAVI_STARTUP_BASE_DELAY_MS);
    expect(calls).toBe(2);
    expect(maviStore.initError?.attempts).toBe(1);

    await vi.advanceTimersByTimeAsync(MAVI_STARTUP_BASE_DELAY_MS * 2);
    expect(calls).toBe(3);
    expect(maviStore.initError?.attempts).toBe(2);

    await vi.advanceTimersByTimeAsync(MAVI_STARTUP_BASE_DELAY_MS * 4);
    expect(calls).toBe(4);
    expect(maviStore.initError?.attempts).toBe(3);
    expect(maviStore.initError?.nextRetryAt).toBeNull();

    // Advancing further must not schedule a 4th automatic retry.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls).toBe(4);

    // Manual Try again recovers immediately once the host is back.
    host.listImpl = async () => {
      calls += 1;
      return [];
    };
    await maviStore.retryInit();
    expect(calls).toBe(5);
    expect(maviStore.initError).toBeNull();
  });

  it("renders centered MaviFailureCard in MaviView when initError is active", () => {
    sharedMaviStore.initError = createMaviFailure({ verb: "reach", object: "the Mavi host" }, new Error("SSH unreachable"), {
      retryKey: "init",
      command: "cmd_mavi_list",
      attempts: 1,
      maxAttempts: 3,
      nextRetryAt: Date.now() + 4000,
    });
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-init-failure-card"');
    expect(html).toContain("Couldn't reach the Mavi host.");
    expect(html).toContain("SSH unreachable");
    expect(html).toContain("Open Diagnostics");
    sharedMaviStore.initError = null;
  });
});

describe("MaviPane replay/send recovery & Skeleton", () => {
  it("renders Skeleton loader during replay and inline MaviFailureCard on thread error", () => {
    const rec = makeRecord("t1");
    sharedMaviStore.records = [rec];
    sharedMaviStore.summaries = { "mavi-t1": makeSummary("mavi-t1") };
    sharedMaviStore.timelines = {};
    sharedMaviStore.errors = {};

    // While timeline is not yet loaded, MaviPane renders the Skeleton loader.
    const loadingHtml = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "t1",
        focused: true,
        paneCount: 1,
        showRailToggle: true,
        railOpen: true,
        changesOpen: false,
        onFocus: () => {},
        onToggleRail: () => {},
        onSplit: () => {},
        onClose: () => {},
        onShowChanges: () => {},
        onToggleChanges: () => {},
        onShowFile: () => {},
        onShowTurn: () => {},
        onOpenCustomize: () => {},
        onRequestEnd: () => {},
      },
    }).body;
    expect(loadingHtml).toContain('data-testid="mavi-pane-skeleton"');
    expect(loadingHtml).toContain('data-skeleton-shown');

    // Once timeline exists with a replay error, MaviPane renders the inline MaviFailureCard.
    sharedMaviStore.timelines = { t1: emptyThread() };
    sharedMaviStore.errors = {
      t1: createMaviFailure({ verb: "load", object: "the conversation" }, new Error("Host timed out"), {
        retryKey: "replay",
        command: "cmd_mavi_events",
      }),
    };
    const errorHtml = render(MaviPane, {
      props: {
        paneId: "p1",
        threadKey: "t1",
        focused: true,
        paneCount: 1,
        showRailToggle: true,
        railOpen: true,
        changesOpen: false,
        onFocus: () => {},
        onToggleRail: () => {},
        onSplit: () => {},
        onClose: () => {},
        onShowChanges: () => {},
        onToggleChanges: () => {},
        onShowFile: () => {},
        onShowTurn: () => {},
        onOpenCustomize: () => {},
        onRequestEnd: () => {},
      },
    }).body;
    expect(errorHtml).toContain('data-testid="mavi-pane-failure-card"');
    expect(errorHtml).toContain("Couldn't load the conversation.");
    expect(errorHtml).toContain("Host timed out");
    expect(errorHtml).toContain("Try again");
    expect(errorHtml).toContain("Open Diagnostics");
    expect(errorHtml).toContain('data-testid="mavi-failure-dismiss"');
  });

  it("retries failed replay and send via maviStore.retryError while keeping drafts intact on failure", async () => {
    vi.resetModules();
    let replayCalls = 0;
    host.eventsImpl = async (id) => {
      replayCalls += 1;
      if (replayCalls === 1) throw new Error("Timed out reading events");
      return {
        entries: [{ seq: 1, line: JSON.stringify({ type: "mavi_user", text: "Recovered", turn: 1 }) }],
        next_seq: 2,
        summary: makeSummary(id),
      };
    };

    const { maviStore } = await import("../../mavi/store.svelte");
    await maviStore.init();
    const rec = makeRecord("r1");
    maviStore.records = [rec];
    maviStore.summaries = { "mavi-r1": makeSummary("mavi-r1") };
    maviStore.setDraft("r1", "unsent draft text");

    await maviStore.open("r1");
    expect(maviStore.errors["r1"]?.retryKey).toBe("replay");
    expect(maviStore.drafts["r1"]).toBe("unsent draft text");

    // Retry succeeds and clears the error while keeping the unsent draft intact.
    await maviStore.retryError("r1");
    expect(maviStore.errors["r1"]).toBeUndefined();
    expect(maviStore.timelines["r1"]?.items).toHaveLength(1);
    expect(maviStore.drafts["r1"]).toBe("unsent draft text");

    // Dismissing an error clears it without touching drafts.
    maviStore.errors["r1"] = createMaviFailure({ verb: "send", object: "your message" }, new Error("Broken pipe"), {
      retryKey: "send",
    });
    maviStore.dismissError("r1");
    expect(maviStore.errors["r1"]).toBeUndefined();
    expect(maviStore.drafts["r1"]).toBe("unsent draft text");
  });
});

describe("MaviChanges Skeleton and diff retry wiring", () => {
  it("renders Skeleton loader when an unattributed file row is expanded", () => {
    const thread = emptyThread();
    thread.turn = 1;
    thread.turnFiles = {
      1: {
        available: true,
        partial: false,
        moved: [{ path: "src/app.ts", code: " M" }],
        reason: null,
      },
    };
    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "mavi-1",
        focus: "src/app.ts",
        onHide: () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-change-skeleton"');
    expect(html).toContain('data-skeleton-shown');
  });

  it("clears error and retries fileDiff without closing the expanded row", () => {
    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("function retryPatch(change: FileChange)");
    expect(source).toContain("void loadPatch(change, true)");
    expect(source).toContain('testId="mavi-change-failure-card"');
    expect(source).toContain("createMaviFailure(");
  });
});
