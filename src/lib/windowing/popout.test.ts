import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
  sizeCalls: [] as Array<{ label: string; size: unknown }>,
  positionCalls: [] as Array<{ label: string; position: unknown }>,
  maximizeCalls: [] as string[],
}));

vi.mock("@tauri-apps/api/dpi", () => ({
  PhysicalSize: class {
    constructor(
      readonly width: number,
      readonly height: number,
    ) {}
  },
  PhysicalPosition: class {
    constructor(
      readonly x: number,
      readonly y: number,
    ) {}
  },
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    private readonly handlers = new Map<string, (payload?: unknown) => void>();
    private readonly label: string;
    constructor(label: string, options: Record<string, unknown>) {
      this.label = label;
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
    async setSize(size: unknown): Promise<void> {
      tauriWindow.sizeCalls.push({ label: this.label, size });
    }
    async setPosition(position: unknown): Promise<void> {
      tauriWindow.positionCalls.push({ label: this.label, position });
    }
    async maximize(): Promise<void> {
      tauriWindow.maximizeCalls.push(this.label);
    }
  },
}));

import {
  DETACHED_WINDOW_BOUNDS_EVENT,
  DETACHED_WINDOW_CLOSED_EVENT,
  buildPopoutUrl,
  installPopoutWindowSync,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
  restoreDetachedWindows,
} from "./popout";
import type { PersistedDetachedWindow } from "../repos/persist";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.sizeCalls.length = 0;
    tauriWindow.positionCalls.length = 0;
    tauriWindow.maximizeCalls.length = 0;
    tauriWindow.outcome = { kind: "created" };
  });

  afterEach(() => {
    vi.useRealTimers();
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

  it("reuses a provided stable window ID, applies physical bounds, and registers newly opened windows", async () => {
    const opened: PersistedDetachedWindow[] = [];
    const bounds = { x: 240, y: 160, width: 1200, height: 840, maximized: true };
    const result = await openPopoutWindow("diff", "/work/app/", {
      tauri: true,
      id: "waylode-popout-diff-stable",
      bounds,
      baseHref: "http://localhost:1420/",
      onOpened: (entry) => opened.push(entry),
    });

    expect(result.opened).toBe(true);
    expect(result.label).toBe("waylode-popout-diff-stable");
    expect(tauriWindow.sizeCalls).toEqual([
      { label: "waylode-popout-diff-stable", size: expect.objectContaining({ width: 1200, height: 840 }) },
    ]);
    expect(tauriWindow.positionCalls).toEqual([
      { label: "waylode-popout-diff-stable", position: expect.objectContaining({ x: 240, y: 160 }) },
    ]);
    expect(tauriWindow.maximizeCalls).toEqual(["waylode-popout-diff-stable"]);
    expect(opened).toEqual([
      {
        id: "waylode-popout-diff-stable",
        kind: "diff",
        repoPath: "/work/app",
        bounds,
      },
    ]);
  });

  it("clamps saved bounds to live monitors during restoreDetachedWindows and continues past failures", async () => {
    const created: Array<{ label: string; bounds?: unknown }> = [];
    const errors: Array<{ id: string; err: unknown }> = [];
    const entries: PersistedDetachedWindow[] = [
      {
        id: "waylode-popout-diff-orphan",
        kind: "diff",
        repoPath: "/work/alpha",
        bounds: { x: 9000, y: 9000, width: 1180, height: 820, maximized: false },
      },
      {
        id: "waylode-popout-terminal-fail",
        kind: "terminal",
        repoPath: "/work/beta",
      },
      {
        id: "waylode-popout-terminal-ok",
        kind: "terminal",
        repoPath: "/work/gamma",
        bounds: { x: 100, y: 100, width: 960, height: 620, maximized: false },
      },
    ];

    const results = await restoreDetachedWindows(entries, {
      tauri: true,
      baseHref: "http://localhost:1420/",
      getMonitors: async () => [{ x: 0, y: 0, width: 1920, height: 1080 }],
      createWebviewWindow: async (label, options) => {
        if (label === "waylode-popout-terminal-fail") {
          throw new Error("spawn refused");
        }
        created.push({ label, bounds: options.bounds });
      },
      onError: (entry, err) => errors.push({ id: entry.id, err }),
    });

    expect(results).toHaveLength(3);
    expect(results.map((r) => r.opened)).toEqual([true, false, true]);
    expect(errors).toHaveLength(1);
    expect(errors[0].id).toBe("waylode-popout-terminal-fail");

    // Off-screen coordinates from a missing monitor were clamped onto the 1920x1080 display.
    const orphanBounds = created[0].bounds as { x: number; y: number; width: number; height: number };
    expect(orphanBounds.x).toBeGreaterThanOrEqual(0);
    expect(orphanBounds.x + orphanBounds.width).toBeLessThanOrEqual(1920);
    expect(orphanBounds.y).toBeGreaterThanOrEqual(0);
    expect(orphanBounds.y + orphanBounds.height).toBeLessThanOrEqual(1080);

    // On-screen coordinates were preserved verbatim.
    expect(created[1]).toEqual({
      label: "waylode-popout-terminal-ok",
      bounds: { x: 100, y: 100, width: 960, height: 620, maximized: false },
    });
  });

  it("emits debounced move/resize events and immediate close events to the main window", async () => {
    vi.useFakeTimers();
    let onMovedHandler: (() => void) | null = null;
    let onResizedHandler: (() => void) | null = null;
    let onCloseHandler: (() => void | Promise<void>) | null = null;
    const emitted: Array<{ event: string; payload: unknown }> = [];

    const dispose = await installPopoutWindowSync(
      { kind: "diff", repoPath: "/work/app" },
      {
        tauri: true,
        debounceMs: 300,
        getWindow: () => ({
          label: "waylode-popout-diff-7",
          outerSize: async () => ({ width: 1100, height: 780 }),
          outerPosition: async () => ({ x: 150, y: 90 }),
          isMaximized: async () => false,
          onMoved: async (h) => {
            onMovedHandler = h;
            return () => {};
          },
          onResized: async (h) => {
            onResizedHandler = h;
            return () => {};
          },
          onCloseRequested: async (h) => {
            onCloseHandler = h;
            return () => {};
          },
        }),
        emitToMain: async (event, payload) => {
          emitted.push({ event, payload });
        },
      },
    );

    onMovedHandler!();
    onResizedHandler!();
    await vi.advanceTimersByTimeAsync(299);
    expect(emitted).toHaveLength(0);

    await vi.advanceTimersByTimeAsync(2);
    expect(emitted).toEqual([
      {
        event: DETACHED_WINDOW_BOUNDS_EVENT,
        payload: {
          id: "waylode-popout-diff-7",
          kind: "diff",
          repoPath: "/work/app",
          bounds: { x: 150, y: 90, width: 1100, height: 780, maximized: false },
        },
      },
    ]);

    // A pending move is cancelled when close fires, and only the close event emits.
    onMovedHandler!();
    await onCloseHandler!();
    await vi.advanceTimersByTimeAsync(500);
    expect(emitted).toHaveLength(2);
    expect(emitted[1]).toEqual({
      event: DETACHED_WINDOW_CLOSED_EVENT,
      payload: { id: "waylode-popout-diff-7" },
    });
    dispose();
  });
});
