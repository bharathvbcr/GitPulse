import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  CASCADE_STEP_PX,
  installWindowStatePersistence,
  windowStateStorageKey,
  type WindowStateStorage,
} from "./windowState";

/** The Tauri window API, as one object the test can drive and inspect. */
const win = {
  label: "main",
  setSize: vi.fn(async () => {}),
  setPosition: vi.fn(async () => {}),
  maximize: vi.fn(async () => {}),
  outerSize: vi.fn(async () => ({ width: 1300, height: 900 })),
  outerPosition: vi.fn(async () => ({ x: 40, y: 50 })),
  isMaximized: vi.fn(async () => false),
  isFullscreen: vi.fn(async () => false),
  onResized: vi.fn(async (_handler: () => void) => unlistenResize),
  onMoved: vi.fn(async (_handler: () => void) => unlistenMove),
};
const unlistenResize = vi.fn();
const unlistenMove = vi.fn();
const availableMonitors = vi.fn(async () => [
  { position: { x: 0, y: 0 }, size: { width: 1920, height: 1080 } },
]);

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => win,
  availableMonitors: () => availableMonitors(),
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

function memoryStorage(initial: Record<string, string> = {}): WindowStateStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => void data.set(key, value),
  };
}

const KEY = "gitpulse_window_state";
const SAVED = JSON.stringify({ x: 100, y: 120, width: 1280, height: 850, maximized: false });

beforeEach(() => {
  vi.useFakeTimers();
  win.label = "main";
  for (const fn of Object.values(win)) {
    if (typeof fn === "function") fn.mockClear();
  }
  unlistenResize.mockClear();
  unlistenMove.mockClear();
  availableMonitors.mockClear();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("installWindowStatePersistence", () => {
  it("does nothing outside Tauri, or with nowhere to store", async () => {
    const outside = await installWindowStatePersistence(false, memoryStorage());
    outside();
    const noStorage = await installWindowStatePersistence(true, null);
    noStorage();
    expect(availableMonitors).not.toHaveBeenCalled();
    expect(win.onResized).not.toHaveBeenCalled();
  });

  it("restores the saved size and position, then listens for changes", async () => {
    const dispose = await installWindowStatePersistence(true, memoryStorage({ [KEY]: SAVED }));
    expect(win.setSize).toHaveBeenCalledWith(expect.objectContaining({ width: 1280, height: 850 }));
    expect(win.setPosition).toHaveBeenCalledWith(expect.objectContaining({ x: 100, y: 120 }));
    expect(win.maximize).not.toHaveBeenCalled();
    expect(win.onResized).toHaveBeenCalledTimes(1);
    expect(win.onMoved).toHaveBeenCalledTimes(1);
    dispose();
  });

  it("maximizes only after the size and position have landed", async () => {
    const order: string[] = [];
    win.setSize.mockImplementationOnce(async () => void order.push("size"));
    win.setPosition.mockImplementationOnce(async () => void order.push("position"));
    win.maximize.mockImplementationOnce(async () => void order.push("maximize"));
    const stored = JSON.stringify({ x: 100, y: 120, width: 1280, height: 850, maximized: true });
    const dispose = await installWindowStatePersistence(true, memoryStorage({ [KEY]: stored }));
    expect(order).toEqual(["size", "position", "maximize"]);
    dispose();
  });

  it("opens at the configured default when nothing was saved", async () => {
    const dispose = await installWindowStatePersistence(true, memoryStorage());
    expect(win.setSize).not.toHaveBeenCalled();
    expect(win.setPosition).not.toHaveBeenCalled();
    dispose();
  });

  it("pulls a rectangle saved on a monitor that is gone back onto one that exists", async () => {
    const offscreen = JSON.stringify({ x: 9000, y: 9000, width: 1280, height: 850, maximized: false });
    const dispose = await installWindowStatePersistence(true, memoryStorage({ [KEY]: offscreen }));
    const position = (win.setPosition.mock.calls as unknown as [{ x: number; y: number }][])[0]?.[0] as { x: number; y: number };
    expect(position.x).toBeLessThan(1920);
    expect(position.y).toBeLessThan(1080);
    dispose();
  });

  it("saves once where a drag ends, not on every move event", async () => {
    const storage = memoryStorage();
    const dispose = await installWindowStatePersistence(true, storage, 400);
    const onMoved = win.onMoved.mock.calls[0]![0] as () => void;
    onMoved();
    onMoved();
    onMoved();
    await vi.advanceTimersByTimeAsync(399);
    expect(storage.data.has(KEY)).toBe(false);
    await vi.advanceTimersByTimeAsync(2);
    expect(JSON.parse(storage.data.get(KEY)!)).toEqual({ x: 40, y: 50, width: 1300, height: 900, maximized: false });
    expect(win.outerSize).toHaveBeenCalledTimes(1);
    dispose();
  });

  it("asks isFullscreen on start and on every resize, the only full-screen signal tao gives", async () => {
    const dispose = await installWindowStatePersistence(true, memoryStorage());
    await vi.advanceTimersByTimeAsync(0);
    expect(win.isFullscreen).toHaveBeenCalledTimes(1);
    (win.onResized.mock.calls[0]![0] as () => void)();
    await vi.advanceTimersByTimeAsync(0);
    expect(win.isFullscreen).toHaveBeenCalledTimes(2);
    dispose();
  });

  it("keeps listening when isFullscreen is unavailable or throws", async () => {
    win.isFullscreen.mockRejectedValueOnce(new Error("gone"));
    const dispose = await installWindowStatePersistence(true, memoryStorage());
    await vi.advanceTimersByTimeAsync(0);
    expect(win.onResized).toHaveBeenCalledTimes(1);
    dispose();
  });

  it("captures once more on dispose so a quit inside the debounce window keeps the last move", async () => {
    const storage = memoryStorage();
    const dispose = await installWindowStatePersistence(true, storage, 400);
    (win.onResized.mock.calls[0]![0] as () => void)();
    dispose();
    expect(unlistenResize).toHaveBeenCalledTimes(1);
    expect(unlistenMove).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(0);
    expect(storage.data.has(KEY)).toBe(true);
    // The pending debounced capture was cancelled, so there is exactly one.
    expect(win.outerSize).toHaveBeenCalledTimes(1);
  });

  it("survives the window disappearing mid-capture", async () => {
    const storage = memoryStorage();
    win.outerSize.mockRejectedValueOnce(new Error("window closed"));
    const dispose = await installWindowStatePersistence(true, storage, 10);
    (win.onMoved.mock.calls[0]![0] as () => void)();
    await vi.advanceTimersByTimeAsync(20);
    expect(storage.data.has(KEY)).toBe(false);
    dispose();
  });

  it("falls back to a no-op disposer when the window API refuses", async () => {
    availableMonitors.mockRejectedValueOnce(new Error("no permission"));
    const dispose = await installWindowStatePersistence(true, memoryStorage({ [KEY]: SAVED }));
    expect(() => dispose()).not.toThrow();
    expect(win.setSize).not.toHaveBeenCalled();
  });

  it("keeps first-time popout initial size instead of inheriting main window bounds", async () => {
    win.label = "waylode-popout-diff-1";
    const storage = memoryStorage({ [KEY]: SAVED });
    const dispose = await installWindowStatePersistence(true, storage, 400, { kind: "diff" });

    expect(win.setSize).not.toHaveBeenCalled();
    expect(win.setPosition).not.toHaveBeenCalled();
    expect(storage.data.get(KEY)).toBe(SAVED);
    dispose();
  });

  it("persists diff and terminal popout moves to their own keys without touching main", async () => {
    win.label = "waylode-popout-terminal-1";
    win.outerSize.mockResolvedValueOnce({ width: 960, height: 620 });
    win.outerPosition.mockResolvedValueOnce({ x: 320, y: 200 });
    const storage = memoryStorage({ [KEY]: SAVED });
    const terminalKey = windowStateStorageKey("terminal");

    const dispose = await installWindowStatePersistence(true, storage, 50, { kind: "terminal" });
    (win.onMoved.mock.calls[0]![0] as () => void)();
    await vi.advanceTimersByTimeAsync(60);

    expect(storage.data.get(KEY)).toBe(SAVED);
    expect(JSON.parse(storage.data.get(terminalKey)!)).toEqual({
      x: 320,
      y: 200,
      width: 960,
      height: 620,
      maximized: false,
    });
    dispose();
  });

  it("cascades repeated popouts based on the window label counter", async () => {
    win.label = "waylode-popout-diff-3";
    const diffKey = windowStateStorageKey("diff");
    const savedDiff = JSON.stringify({ x: 200, y: 150, width: 1180, height: 820, maximized: false });
    const storage = memoryStorage({ [KEY]: SAVED, [diffKey]: savedDiff });

    const dispose = await installWindowStatePersistence(true, storage, 400, { kind: "diff" });

    expect(win.setSize).toHaveBeenCalledWith(expect.objectContaining({ width: 1180, height: 820 }));
    expect(win.setPosition).toHaveBeenCalledWith(
      expect.objectContaining({
        x: 200 + 2 * CASCADE_STEP_PX,
        y: 150 + 2 * CASCADE_STEP_PX,
      }),
    );
    dispose();
  });

  it("clamps a cascaded popout back onto an active monitor when offset pushes it off-screen", async () => {
    win.label = "waylode-popout-terminal-1";
    const terminalKey = windowStateStorageKey("terminal");
    const nearEdge = JSON.stringify({ x: 1820, y: 980, width: 960, height: 620, maximized: false });
    const storage = memoryStorage({ [terminalKey]: nearEdge });

    const dispose = await installWindowStatePersistence(true, storage, 400, {
      kind: "terminal",
      cascadeIndex: 10,
    });

    const position = (win.setPosition.mock.calls as unknown as [{ x: number; y: number }][])[0]?.[0] as {
      x: number;
      y: number;
    };
    expect(position.x).toBeGreaterThanOrEqual(0);
    expect(position.y).toBeGreaterThanOrEqual(0);
    expect(position.x + 960).toBeLessThanOrEqual(1920);
    expect(position.y + 620).toBeLessThanOrEqual(1080);
    dispose();
  });

  it("never cascades the main window even if cascadeIndex is supplied", async () => {
    const dispose = await installWindowStatePersistence(true, memoryStorage({ [KEY]: SAVED }), 400, {
      kind: "main",
      cascadeIndex: 4,
    });

    expect(win.setPosition).toHaveBeenCalledWith(expect.objectContaining({ x: 100, y: 120 }));
    dispose();
  });
});
