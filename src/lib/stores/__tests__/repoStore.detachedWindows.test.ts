import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createRepoStore, type InvokeFn } from "../repoStore";
import {
  STORAGE_KEY_WORKSPACE,
  WORKSPACE_VERSION,
  loadPersistedWorkspace,
  memoryStorage,
  savePersistedWorkspace,
} from "../../repos/persist";

const opts = { caseInsensitive: true };

describe("repoStore detached window manifest lifecycle", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("registers, updates bounds (preserving normal geometry when maximized), and unregisters detached windows in gitpulse_workspace_v1", async () => {
    const storage = memoryStorage();
    const invoke = vi.fn(async () => ({})) as unknown as InvokeFn;
    const store = createRepoStore({ storage, invoke, caseInsensitive: true });

    store.registerDetachedWindow({
      id: "waylode-popout-diff-1",
      kind: "diff",
      repoPath: "/work/alpha/",
    });
    store.registerDetachedWindow({
      id: "waylode-popout-terminal-2",
      kind: "terminal",
      repoPath: "/work/alpha",
    });

    let loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.version).toBe(WORKSPACE_VERSION);
    expect(loaded.detachedWindows).toEqual([
      { id: "waylode-popout-diff-1", kind: "diff", repoPath: "/work/alpha" },
      { id: "waylode-popout-terminal-2", kind: "terminal", repoPath: "/work/alpha" },
    ]);

    // Move & resize updates bounds through the debounced persist path.
    store.updateDetachedWindowBounds("waylode-popout-diff-1", {
      x: 160,
      y: 120,
      width: 1200,
      height: 840,
      maximized: false,
    });
    await vi.advanceTimersByTimeAsync(400);
    loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.detachedWindows?.[0]?.bounds).toEqual({
      x: 160,
      y: 120,
      width: 1200,
      height: 840,
      maximized: false,
    });

    // Maximizing keeps the normal geometry so un-maximize restores properly.
    store.updateDetachedWindowBounds("waylode-popout-diff-1", {
      x: 0,
      y: 0,
      width: 2560,
      height: 1440,
      maximized: true,
    });
    await vi.advanceTimersByTimeAsync(400);
    loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.detachedWindows?.[0]?.bounds).toEqual({
      x: 160,
      y: 120,
      width: 1200,
      height: 840,
      maximized: true,
    });

    // Closing a detached window removes it immediately without waiting for debounce.
    store.unregisterDetachedWindow("waylode-popout-terminal-2");
    loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.detachedWindows).toEqual([
      {
        id: "waylode-popout-diff-1",
        kind: "diff",
        repoPath: "/work/alpha",
        bounds: { x: 160, y: 120, width: 1200, height: 840, maximized: true },
      },
    ]);
    // Main window geometry key was never touched.
    expect(storage.getItem("gitpulse_window_state")).toBeNull();
  });

  it("hydrates persisted detachedWindows during restoreWorkspace and preserves them on save", async () => {
    const storage = memoryStorage();
    savePersistedWorkspace(
      storage,
      {
        version: WORKSPACE_VERSION,
        epoch: 2,
        tabs: [],
        activePath: null,
        recents: [],
        lastClosed: [],
        detachedWindows: [
          {
            id: "waylode-popout-diff-restored",
            kind: "diff",
            repoPath: "/work/repo",
            bounds: { x: 200, y: 150, width: 1180, height: 820, maximized: false },
          },
        ],
      },
      [],
      opts,
    );

    const invoke = vi.fn(async () => ({})) as unknown as InvokeFn;
    const store = createRepoStore({ storage, invoke, caseInsensitive: true });
    await store.restoreWorkspace();

    expect(store.getDetachedWindows()).toEqual([
      {
        id: "waylode-popout-diff-restored",
        kind: "diff",
        repoPath: "/work/repo",
        bounds: { x: 200, y: 150, width: 1180, height: 820, maximized: false },
      },
    ]);
    const raw = JSON.parse(storage.getItem(STORAGE_KEY_WORKSPACE) ?? "{}");
    expect(raw.version).toBe(1);
    expect(raw.detachedWindows).toHaveLength(1);
  });
});
