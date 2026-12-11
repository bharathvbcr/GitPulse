import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    private readonly handlers = new Map<string, (payload?: unknown) => void>();
    constructor(label: string, options: Record<string, unknown>) {
      tauriWindow.created.push({ label, options });
      // The real window reports its outcome after the listeners are attached.
      queueMicrotask(() => {
        const outcome = tauriWindow.outcome;
        if (outcome.kind === "created") this.handlers.get("tauri://created")?.();
        else this.handlers.get("tauri://error")?.(outcome.error);
      });
    }
    once(event: string, handler: (payload?: unknown) => void): Promise<() => void> {
      this.handlers.set(event, handler);
      return Promise.resolve(() => {});
    }
  },
}));

import {
  buildBrokeredPopoutUrl,
  buildPopoutUrl,
  openBrokeredPopoutWindow,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
} from "./popout";
import {
  DIFF_SELECTION_CHANGED_EVENT,
  emitDiffSelectionChanged,
  listenDiffSelectionChanged,
  listenTerminalHandoffEvents,
  TERMINAL_HANDOFF_INCOMING_EVENT,
  TERMINAL_HANDOFF_RELEASED_EVENT,
  TERMINAL_HANDOFF_REVERTED_EVENT,
} from "./popoutEvents";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.outcome = { kind: "created" };
  });

  it("opens a sized, titled window at the popout URL once Tauri reports it created", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(tauriWindow.created).toEqual([
      {
        label: result.label,
        options: { url: result.url, title: "Waylode Diff — app", width: 1180, height: 820 },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({ kind: "diff", repoPath: "/work/app" });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(tauriWindow.created[1].options).toMatchObject({ title: "Waylode Terminal", width: 960, height: 620 });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    tauriWindow.outcome = { kind: "error", error: new Error("a window with that label already exists") };
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    tauriWindow.outcome = { kind: "error", error: "denied by capability" };
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });

  it("builds and parses compact brokered popout URLs without repo query params", () => {
    const diffUrl = buildBrokeredPopoutUrl("diff", "uuid-diff-123", "http://localhost:1420/?repo=old");
    expect(diffUrl).toBe("http://localhost:1420/?popout=diff&id=uuid-diff-123");
    expect(parsePopoutQuery(new URL(diffUrl).search)).toEqual({
      kind: "diff",
      repoPath: null,
      id: "uuid-diff-123",
    });

    const termUrl = buildBrokeredPopoutUrl("terminal", "uuid-term-456", "http://localhost:1420/");
    expect(termUrl).toBe("http://localhost:1420/?popout=terminal&id=uuid-term-456");
    expect(parsePopoutQuery(new URL(termUrl).search)).toEqual({
      kind: "terminal",
      repoPath: null,
      id: "uuid-term-456",
    });
  });

  it("registers a typed descriptor via broker and opens with ?popout=...&id=...", async () => {
    const register = vi.fn().mockResolvedValue("popout-uuid-99");
    const result = await openBrokeredPopoutWindow(
      {
        kind: "diff",
        repo_path: "/work/app",
        selection_kind: "file",
        file_path: "src/main.rs",
        is_staged: true,
        commit_id: null,
        compare_base: null,
        view_mode: "split",
        follow_main: true,
      },
      {
        tauri: true,
        baseHref: "http://localhost:1420/",
        register,
      },
    );
    expect(register).toHaveBeenCalledTimes(1);
    expect(result.opened).toBe(true);
    expect(result.popoutId).toBe("popout-uuid-99");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&id=popout-uuid-99");
    expect(tauriWindow.created[0].options.url).toBe("http://localhost:1420/?popout=diff&id=popout-uuid-99");
  });
});

describe("popout cross-window event bridge", () => {
  it("broadcasts diff selection changes only from the main Tauri window", () => {
    const emitFn = vi.fn().mockResolvedValue(undefined);
    const payload = {
      repoPath: "/work/app",
      selectionKind: "file" as const,
      filePath: "src/lib.rs",
      isStaged: false,
      commitId: null,
      compareBase: null,
    };

    emitDiffSelectionChanged(payload, { tauri: true, popout: false, emitFn });
    expect(emitFn).toHaveBeenCalledWith(DIFF_SELECTION_CHANGED_EVENT, payload);

    // Suppressed inside popout windows to prevent feedback loops.
    emitFn.mockClear();
    emitDiffSelectionChanged(payload, { tauri: true, popout: true, emitFn });
    expect(emitFn).not.toHaveBeenCalled();

    // Suppressed outside Tauri.
    emitDiffSelectionChanged(payload, { tauri: false, popout: false, emitFn });
    expect(emitFn).not.toHaveBeenCalled();
  });

  it("subscribes to diff-selection-changed and terminal handoff lifecycle events", async () => {
    const handlers = new Map<string, (event: { payload: unknown }) => void>();
    const unlistenSpies: Array<ReturnType<typeof vi.fn>> = [];
    const listenFn = vi.fn(async (eventName: string, cb: (event: { payload: unknown }) => void) => {
      handlers.set(eventName, cb);
      const un = vi.fn();
      unlistenSpies.push(un);
      return un;
    });

    const onDiff = vi.fn();
    const unsubDiff = listenDiffSelectionChanged(onDiff, {
      tauri: true,
      listenFn: listenFn as never,
    });

    const onReleased = vi.fn();
    const onReverted = vi.fn();
    const onIncoming = vi.fn();
    const unsubHandoff = listenTerminalHandoffEvents(
      { onReleased, onReverted, onIncoming },
      { tauri: true, listenFn: listenFn as never },
    );

    await Promise.resolve();
    handlers.get(DIFF_SELECTION_CHANGED_EVENT)?.({
      payload: {
        repoPath: "/work/app",
        selectionKind: "commit",
        filePath: null,
        isStaged: false,
        commitId: "abc123",
        compareBase: null,
      },
    });
    expect(onDiff).toHaveBeenCalledWith(
      expect.objectContaining({ selectionKind: "commit", commitId: "abc123" }),
    );

    handlers.get(TERMINAL_HANDOFF_RELEASED_EVENT)?.({
      payload: { session_id: "term-1", popout_id: "pop-1" },
    });
    expect(onReleased).toHaveBeenCalledWith({ session_id: "term-1", popout_id: "pop-1" });

    handlers.get(TERMINAL_HANDOFF_REVERTED_EVENT)?.({
      payload: {
        session_id: "term-1",
        popout_id: "pop-1",
        repo_path: "/work/app",
        launcher: "shell",
        title: "zsh",
        reason: "lease_expired",
      },
    });
    expect(onReverted).toHaveBeenCalledWith(
      expect.objectContaining({ session_id: "term-1", reason: "lease_expired" }),
    );

    handlers.get(TERMINAL_HANDOFF_INCOMING_EVENT)?.({
      payload: {
        session_id: "term-1",
        popout_id: "pop-redock",
        repo_path: "/work/app",
        launcher: "shell",
        title: "zsh",
      },
    });
    expect(onIncoming).toHaveBeenCalledWith(
      expect.objectContaining({ session_id: "term-1", popout_id: "pop-redock" }),
    );

    unsubDiff();
    unsubHandoff();
    for (const spy of unlistenSpies) {
      expect(spy).toHaveBeenCalledTimes(1);
    }
  });
});
