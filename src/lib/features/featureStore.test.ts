// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../repos/persist";
import { createFeatureStore, FEATURES_CACHE_KEY, type FeaturesView } from "./featureStore";

function answer(over: Partial<FeaturesView> = {}): FeaturesView {
  return { disabled: [], managed: [], unreadable: false, error: null, knownBackground: [], ...over };
}

describe("featureStore", () => {
  it("renders from the sanitized last-known copy before Rust answers", () => {
    const storage = memoryStorage({
      [FEATURES_CACHE_KEY]: JSON.stringify(["view:mavi", "view:work", "view:nope"]),
    });
    const store = createFeatureStore({ invoke: vi.fn(), storage });
    expect(get(store).disabled).toEqual(["view:mavi"]);
    expect(get(store).loaded).toBe(false);
  });

  it("ignores a corrupt copy", () => {
    const storage = memoryStorage({ [FEATURES_CACHE_KEY]: "{not json" });
    expect(get(createFeatureStore({ invoke: vi.fn(), storage })).disabled).toEqual([]);
  });

  it("replaces the state and the copy with Rust's answer, and only then writes the copy", async () => {
    const storage = memoryStorage();
    const invoke = vi.fn().mockResolvedValue(answer({ disabled: ["view:code", "view:zzz"] }));
    const store = createFeatureStore({ invoke: invoke as never, storage });
    expect(storage.getItem(FEATURES_CACHE_KEY)).toBeNull();
    await store.load();
    expect(invoke).toHaveBeenCalledWith("cmd_features");
    expect(get(store)).toMatchObject({ disabled: ["view:code"], unknown: ["view:zzz"], loaded: true });
    expect(JSON.parse(storage.getItem(FEATURES_CACHE_KEY) ?? "null")).toEqual(["view:code"]);
  });

  it("keeps the last-known state and says so when Rust fails", async () => {
    const storage = memoryStorage({ [FEATURES_CACHE_KEY]: JSON.stringify(["view:mavi"]) });
    const store = createFeatureStore({
      invoke: vi.fn().mockRejectedValue(new Error("boom")) as never,
      storage,
    });
    await store.load();
    expect(get(store)).toMatchObject({ disabled: ["view:mavi"], error: "boom", loaded: false });
    expect(storage.getItem(FEATURES_CACHE_KEY)).toBe(JSON.stringify(["view:mavi"]));
  });

  it("saves through cmd_features_save, preserving ids this build does not know", async () => {
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(answer({ disabled: ["view:future"] }))
      .mockResolvedValueOnce(answer({ disabled: ["view:mavi", "view:future"] }));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    expect(await store.save(["view:mavi", "view:work"])).toBe(true);
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", {
      disabled: ["view:mavi", "view:future"],
      // The whole set was asked for, so Rust is not told to save a difference.
      base: null,
    });
    expect(get(store).disabled).toEqual(["view:mavi"]);
  });

  it("refuses to save while the block is unreadable, without calling Rust", async () => {
    const invoke = vi.fn().mockResolvedValueOnce(answer({ unreadable: true, error: "not an object" }));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    expect(await store.save(["view:mavi"])).toBe(false);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(get(store)).toMatchObject({ unreadable: true, error: "not an object" });
  });

  it("refuses to save before Rust has answered, without calling Rust", async () => {
    const storage = memoryStorage({ [FEATURES_CACHE_KEY]: JSON.stringify(["view:mavi"]) });
    const invoke = vi.fn().mockRejectedValueOnce(new Error("boom"));
    const store = createFeatureStore({ invoke: invoke as never, storage });
    await store.load();
    expect(await store.save(["view:code"])).toBe(false);
    // Only the failed load reached Rust: the cached copy never overwrites its list.
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).not.toHaveBeenCalledWith("cmd_features_save", expect.anything());
    expect(get(store)).toMatchObject({ disabled: ["view:mavi"], loaded: false });
    expect(get(store).error).toMatch(/not been read yet/);
  });

  it("adopts answers in the order they were asked, so a slow load never undoes a save", async () => {
    let finishLoad!: (view: FeaturesView) => void;
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(answer({ disabled: [] }))
      .mockImplementationOnce(() => new Promise<FeaturesView>((resolve) => (finishLoad = resolve)))
      .mockResolvedValueOnce(answer({ disabled: ["view:mavi"] }));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    const reload = store.load();
    const saved = store.save(["view:mavi"]);
    await Promise.resolve();
    // The save waits for the load issued before it.
    expect(invoke).toHaveBeenCalledTimes(2);
    finishLoad(answer({ disabled: [] }));
    await reload;
    expect(await saved).toBe(true);
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", { disabled: ["view:mavi"], base: null });
    expect(get(store).disabled).toEqual(["view:mavi"]);
  });

  it("keeps both of two quick toggles made before the first answer", async () => {
    let finishFirst!: (view: FeaturesView) => void;
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(answer({ disabled: [] }))
      .mockImplementationOnce(() => new Promise<FeaturesView>((resolve) => (finishFirst = resolve)))
      .mockImplementationOnce(async (_cmd: string, args: { disabled: string[] }) => answer({ disabled: args.disabled }));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    const first = store.setFeature("view:mavi", false);
    const second = store.setFeature("bg:ci-watch", false);
    await Promise.resolve();
    finishFirst(answer({ disabled: ["view:mavi"] }));
    expect(await first).toBe(true);
    expect(await second).toBe(true);
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", {
      disabled: ["view:mavi", "bg:ci-watch"],
      base: ["view:mavi"],
    });
    expect(get(store).disabled).toEqual(["view:mavi", "bg:ci-watch"]);
  });

  it("surfaces a refused save and keeps the old set", async () => {
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(answer({ disabled: ["view:code"] }))
      .mockRejectedValueOnce(new Error("too many ids"));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    expect(await store.save(["view:mavi"])).toBe(false);
    expect(get(store)).toMatchObject({ disabled: ["view:code"], error: "too many ids" });
  });

  it("hydrates from a boot snapshot without invoking cmd_features and records section errors", () => {
    const invoke = vi.fn();
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });

    store.hydrate(answer({ disabled: ["view:mavi"] }));
    expect(invoke).not.toHaveBeenCalled();
    expect(get(store)).toMatchObject({ loaded: true, disabled: ["view:mavi"], error: null });

    store.recordError("boot features section failed");
    expect(get(store).error).toBe("boot features section failed");
  });
});
