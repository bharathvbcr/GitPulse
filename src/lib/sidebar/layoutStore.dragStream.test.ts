import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../repos/persist";

describe("sidebar layout drag stream", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.resetModules();
  });

  it("follows a drag in memory, clamped, and saves only when the gesture ends", async () => {
    const storage = memoryStorage({});
    vi.stubGlobal("window", { localStorage: storage });
    vi.resetModules();
    const { createLayoutStore, loadLayout, STORAGE_KEY } = await import("./layoutStore");
    const { INTERFACE_PREFS_STORAGE_KEY } = await import("../stores/interfaceStore");
    const store = createLayoutStore();
    store.setWidthLive(100_000);
    const maxWidth = get(store).width;
    expect(maxWidth).toBe(loadLayout(JSON.stringify({ width: 100_000 })).width);
    expect(storage.getItem(STORAGE_KEY)).toBeNull();
    expect(storage.getItem(INTERFACE_PREFS_STORAGE_KEY)).toBeNull();
    store.setWidthLive(-5);
    expect(get(store).width).toBe(loadLayout(JSON.stringify({ width: -5 })).width);
    expect(storage.getItem(INTERFACE_PREFS_STORAGE_KEY)).toBeNull();
    store.setWidth(get(store).width);
    expect(JSON.parse(storage.getItem(INTERFACE_PREFS_STORAGE_KEY) ?? "{}").sidebarLayout.width).toBe(
      get(store).width,
    );
    expect(storage.getItem(STORAGE_KEY)).toBeNull();
  });
});
