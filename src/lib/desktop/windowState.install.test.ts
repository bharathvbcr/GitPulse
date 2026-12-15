import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

  it("isolates diff and terminal persistence from main and preserves defaults when empty", async () => {
    const diffKey = windowStateStorageKey("diff");
    const termKey = windowStateStorageKey("terminal");
    const storage = memoryStorage({ [KEY]: SAVED });

    // A diff pop-out with no saved diff state does not inherit main's bounds.
    win.label = "waylode-popout-diff-1";
    const disposeDiff = await installWindowStatePersistence(true, storage, 50, { kind: "diff" });
    expect(win.setSize).not.toHaveBeenCalled();
    expect(win.setPosition).not.toHaveBeenCalled();

    win.outerSize.mockResolvedValueOnce({ width: 1180, height: 820 });
    win.outerPosition.mockResolvedValueOnce({ x: 220, y: 160 });
    (win.onMoved.mock.calls[0]![0] as () => void)();
    await vi.advanceTimersByTimeAsync(60);

    expect(JSON.parse(storage.data.get(diffKey)!)).toEqual({
      x: 220,
      y: 160,
      width: 1180,
      height: 820,
      maximized: false,
    });
    expect(storage.data.get(KEY)).toBe(SAVED);
    disposeDiff();

    // A terminal pop-out restores and writes only its own slot.
    const savedTerm = JSON.stringify({ x: 300, y: 240, width: 960, height: 620, maximized: false });
    storage.setItem(termKey, savedTerm);
    win.label = "waylode-popout-terminal-1";
    const disposeTerm = await installWindowStatePersistence(true, storage, 50, {
      kind: "terminal",
    });
    expect(win.setSize).toHaveBeenCalledWith(expect.objectContaining({ width: 960, height: 620 }));
    expect(win.setPosition).toHaveBeenCalledWith(expect.objectContaining({ x: 300, y: 240 }));
    disposeTerm();
  });

  it("cascades consecutive pop-out windows diagonally from win.label", async () => {
    const diffKey = windowStateStorageKey("diff");
    const savedDiff = JSON.stringify({ x: 100, y: 120, width: 1180, height: 820, maximized: false });
    const storage = memoryStorage({ [diffKey]: savedDiff });

    win.label = "waylode-popout-diff-3";
    const dispose = await installWindowStatePersistence(true, storage, 400, { kind: "diff" });
    expect(win.setPosition).toHaveBeenCalledWith(
      expect.objectContaining({
        x: 100 + 2 * CASCADE_STEP_PX,
        y: 120 + 2 * CASCADE_STEP_PX,
      }),
    );
    dispose();

    // Explicit cascadeIndex overrides label parsing.
    win.setPosition.mockClear();
    win.label = "waylode-popout-diff-1";
    const disposeExplicit = await installWindowStatePersistence(
      true,
      memoryStorage({ [diffKey]: savedDiff }),
      400,
      {
        kind: "diff",
        cascadeIndex: 4,
      },
    );
    expect(win.setPosition).toHaveBeenCalledWith(
      expect.objectContaining({
        x: 100 + 4 * CASCADE_STEP_PX,
        y: 120 + 4 * CASCADE_STEP_PX,
      }),
    );
    disposeExplicit();

    // Main windows never cascade from win.label.
    win.setPosition.mockClear();
    win.label = "waylode-popout-diff-4";
    const disposeMain = await installWindowStatePersistence(
      true,
      memoryStorage({ [KEY]: SAVED }),
      400,
      { kind: "main" },
    );
    expect(win.setPosition).toHaveBeenCalledWith(expect.objectContaining({ x: 100, y: 120 }));
    disposeMain();
  });

  it("clamps a cascaded pop-out back onto an active monitor when offset steps off-screen", async () => {
    const diffKey = windowStateStorageKey("diff");
    // Saved near the bottom-right corner: 100px visible before cascading,
    // but a 4-step cascade (+112px) pushes it completely off the 1920x1080 display.
    const edgeDiff = JSON.stringify({ x: 1820, y: 980, width: 1180, height: 820, maximized: false });
    win.label = "waylode-popout-diff-5";

    const dispose = await installWindowStatePersistence(
      true,
      memoryStorage({ [diffKey]: edgeDiff }),
      400,
      { kind: "diff" },
    );
    const position = (win.setPosition.mock.calls as unknown as [{ x: number; y: number }][])[0]?.[0];
    expect(position).toBeDefined();
    expect(position!.x).toBeGreaterThanOrEqual(0);
    expect(position!.y).toBeGreaterThanOrEqual(0);
    expect(position!.x + 1180).toBeLessThanOrEqual(1920);
    expect(position!.y + 820).toBeLessThanOrEqual(1080);
    dispose();
  });
});

describe("PopoutShell and App window-state lifecycle wiring", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const popoutShellSource = readFileSync(join(here, "../components/PopoutShell.svelte"), "utf8");
  const appSource = readFileSync(join(here, "../../App.svelte"), "utf8");

  it("wires per-kind persistence with unmount disposal tracking in PopoutShell.svelte", () => {
    expect(popoutShellSource).toContain("installWindowStatePersistence(isTauri(), undefined, undefined, {");
    expect(popoutShellSource).toContain("kind: target.kind");
    expect(popoutShellSource).toContain("if (disposed)");
    expect(popoutShellSource).toContain("dispose();");
    expect(popoutShellSource).toContain("disposeWindowState?.();");
  });

  it("restricts App.svelte window-state persistence to main (non-popout) windows", () => {
    expect(appSource).toMatch(
      /if\s*\(!isPopoutMode\)\s*\{\s*void installWindowStatePersistence\(isTauri\(\),\s*undefined,\s*undefined,\s*\{\s*kind:\s*"main"\s*\}\)/,
    );
  });
});
