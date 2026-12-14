import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());
const unlistenResize = vi.fn();

const win = {
  isFullscreen: vi.fn(async () => false),
  onResized: vi.fn(async (_handler: () => void) => unlistenResize),
};

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => win,
}));

import { installWindowStatePersistence, type WindowStateStorage } from "./windowState";

function memoryStorage(
  initial: Record<string, string> = {},
): WindowStateStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => void data.set(key, value),
    removeItem: (key) => void data.delete(key),
  };
}

const KEY = "gitpulse_window_state";
const SAVED = JSON.stringify({ x: 100, y: 120, width: 1280, height: 850, maximized: false });

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(true);
  for (const fn of Object.values(win)) fn.mockClear();
  unlistenResize.mockClear();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("installWindowStatePersistence", () => {
  it("does nothing outside Tauri", async () => {
    const storage = memoryStorage({ [KEY]: SAVED });
    const outside = await installWindowStatePersistence(false, storage);
    outside();
    expect(invokeMock).not.toHaveBeenCalled();
    expect(win.onResized).not.toHaveBeenCalled();
    expect(storage.data.has(KEY)).toBe(true);
  });

  it("migrates valid legacy gitpulse_window_state once to Rust and removes the localStorage key", async () => {
    const storage = memoryStorage({ [KEY]: SAVED });
    const dispose = await installWindowStatePersistence(true, storage);
    expect(invokeMock).toHaveBeenCalledWith("cmd_migrate_window_geometry", {
      bounds: { x: 100, y: 120, width: 1280, height: 850, maximized: false },
    });
    expect(storage.data.has(KEY)).toBe(false);
    dispose();
  });

  it("drops invalid legacy gitpulse_window_state without calling Rust", async () => {
    const storage = memoryStorage({ [KEY]: "{corrupt" });
    const dispose = await installWindowStatePersistence(true, storage);
    expect(invokeMock).not.toHaveBeenCalled();
    expect(storage.data.has(KEY)).toBe(false);
    dispose();
  });

  it("asks isFullscreen on start and on every resize without writing localStorage", async () => {
    const storage = memoryStorage();
    const dispose = await installWindowStatePersistence(true, storage);
    await Promise.resolve();
    expect(win.isFullscreen).toHaveBeenCalledTimes(1);
    (win.onResized.mock.calls[0]![0] as () => void)();
    await Promise.resolve();
    expect(win.isFullscreen).toHaveBeenCalledTimes(2);
    expect(storage.data.has(KEY)).toBe(false);
    dispose();
    expect(unlistenResize).toHaveBeenCalledTimes(1);
  });

  it("keeps listening when isFullscreen throws", async () => {
    win.isFullscreen.mockRejectedValueOnce(new Error("gone"));
    const dispose = await installWindowStatePersistence(true, memoryStorage());
    await Promise.resolve();
    expect(win.onResized).toHaveBeenCalledTimes(1);
    dispose();
  });
});
