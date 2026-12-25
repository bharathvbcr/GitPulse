// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import { PREPARE_DELAY_MS, preparePalette } from "./prepare";
import { forgetRecentFiles, MAX_RECENT_FILES, noteFileOpened, recentFiles, trackRecentFiles } from "./recentFiles";

describe("having the palette ready", () => {
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());
  const state = (currentPath: string | null, hasHydrated = true, trustRequired = false) => ({ currentPath, hasHydrated, trustRequired });
  const setup = () => {
    const store = writable(state(null));
    const deps = { warm: vi.fn(async () => {}), loadPalette: vi.fn(async () => ({})), onScreen: vi.fn(() => true) };
    return { store, deps, stop: preparePalette(store, deps) };
  };

  it("prepares the repository that stays on screen, once", () => {
    const { store, deps } = setup();
    store.set(state("/a"));
    vi.advanceTimersByTime(PREPARE_DELAY_MS / 2);
    store.set(state("/b"));
    for (let i = 0; i < 5; i++) { vi.advanceTimersByTime(PREPARE_DELAY_MS); store.set(state("/b")); }
    expect(deps.warm.mock.calls).toEqual([["/b"]]);
    store.set(state("/a"));
    vi.advanceTimersByTime(PREPARE_DELAY_MS);
    expect(deps.warm).toHaveBeenLastCalledWith("/a");
    expect(deps.loadPalette).toHaveBeenCalledTimes(1);
  });

  it("does nothing for a repository that is loading, untrusted, off screen or gone", () => {
    const { store, deps, stop } = setup();
    for (const waiting of [state("/a", false), state("/a", true, true), state(null)]) {
      store.set(waiting);
      vi.advanceTimersByTime(PREPARE_DELAY_MS);
    }
    deps.onScreen.mockReturnValueOnce(false);
    store.set(state("/a"));
    vi.advanceTimersByTime(PREPARE_DELAY_MS);
    expect(deps.warm).not.toHaveBeenCalled();
    // Back on screen: the next publish tries again.
    store.set(state("/a"));
    vi.advanceTimersByTime(PREPARE_DELAY_MS);
    expect(deps.warm).toHaveBeenCalledTimes(1);
    store.set(state("/b"));
    stop();
    vi.advanceTimersByTime(PREPARE_DELAY_MS);
    expect(deps.warm).toHaveBeenCalledTimes(1);
  });

  it("tries a failed code load again", async () => {
    const { store, deps } = setup();
    deps.loadPalette.mockRejectedValueOnce(Error("chunk"));
    store.set(state("/a"));
    await vi.advanceTimersByTimeAsync(PREPARE_DELAY_MS);
    store.set(state("/b"));
    await vi.advanceTimersByTimeAsync(PREPARE_DELAY_MS);
    expect(deps.loadPalette).toHaveBeenCalledTimes(2);
  });
});

describe("recent files", () => {
  beforeEach(forgetRecentFiles);
  it("keeps each repository's own, newest first, bounded", () => {
    const store = writable<{ currentPath: string | null; selectedFilePath: string | null }>({ currentPath: "/a", selectedFilePath: null });
    const stop = trackRecentFiles(store);
    for (const file of ["one", "two", "one"]) store.set({ currentPath: "/a", selectedFilePath: file });
    store.set({ currentPath: "/b", selectedFilePath: "three" });
    expect(recentFiles("/a")).toEqual(["one", "two"]);
    expect(recentFiles("/b")).toEqual(["three"]);
    stop();
    store.set({ currentPath: "/b", selectedFilePath: "four" });
    expect(recentFiles("/b")).toEqual(["three"]);
    for (let i = 0; i < 100; i++) noteFileOpened("/a", `f${i}`);
    expect(recentFiles("/a")).toHaveLength(MAX_RECENT_FILES);
    for (let i = 0; i < 50; i++) noteFileOpened(`/r${i}`, "x");
    expect(recentFiles("/a")).toEqual([]);
    expect(recentFiles("/r49")).toEqual(["x"]);
  });
});
