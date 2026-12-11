import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../repos/persist";
import {
  createFeatureStore,
  FEATURES_CACHE_KEY,
  LEGACY_INTERFACE_PREFS_KEY,
  type FeaturesView,
} from "./featureStore";
import { isFeatureEnabled } from "./clamp";

function answer(over: Partial<FeaturesView> = {}): FeaturesView {
  return {
    disabled: [],
    enabled: [],
    unreadable: false,
    error: null,
    knownBackground: ["bg:ci-watch", "bg:devmap-live-refresh", "bg:github-alerts"],
    knownOptInBackground: ["bg:auto-coverage", "bg:update-check"],
    ...over,
  };
}

describe("featureStore", () => {
  it("renders from the sanitized last-known copy before Rust answers, keeping opt-in jobs off", () => {
    const storage = memoryStorage({
      [FEATURES_CACHE_KEY]: JSON.stringify(["view:mavi", "view:work", "view:nope"]),
    });
    const store = createFeatureStore({ invoke: vi.fn(), storage });
    const s = get(store);
    expect(s.disabled).toEqual(["view:mavi"]);
    expect(s.enabled).toEqual([]);
    expect(s.loaded).toBe(false);
    expect(isFeatureEnabled("bg:auto-coverage", s)).toBe(false);
    expect(isFeatureEnabled("bg:update-check", s)).toBe(false);
  });

  it("ignores a corrupt copy", () => {
    const storage = memoryStorage({ [FEATURES_CACHE_KEY]: "{not json" });
    expect(get(createFeatureStore({ invoke: vi.fn(), storage })).disabled).toEqual([]);
  });

  it("replaces the state and the copy with Rust's answer, and only then writes the copy", async () => {
    const storage = memoryStorage();
    const invoke = vi
      .fn()
      .mockResolvedValue(answer({ disabled: ["view:code", "view:zzz"], enabled: ["bg:auto-coverage"] }));
    const store = createFeatureStore({ invoke: invoke as never, storage });
    expect(storage.getItem(FEATURES_CACHE_KEY)).toBeNull();
    await store.load();
    expect(invoke).toHaveBeenCalledWith("cmd_features");
    expect(get(store)).toMatchObject({
      disabled: ["view:code"],
      enabled: ["bg:auto-coverage"],
      unknown: ["view:zzz"],
      loaded: true,
    });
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
    });
    expect(get(store).disabled).toEqual(["view:mavi"]);
  });

  it("toggles opt-in background jobs through enabled without clobbering unknown enabled ids", async () => {
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(answer({ enabled: ["bg:future-opt-in"] }))
      .mockResolvedValueOnce(answer({ enabled: ["bg:auto-coverage", "bg:future-opt-in"] }))
      .mockResolvedValueOnce(answer({ enabled: ["bg:future-opt-in"] }));
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    expect(isFeatureEnabled("bg:auto-coverage", get(store))).toBe(false);

    expect(await store.setFeature("bg:auto-coverage", true)).toBe(true);
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", {
      disabled: [],
      enabled: ["bg:auto-coverage", "bg:future-opt-in"],
    });
    expect(isFeatureEnabled("bg:auto-coverage", get(store))).toBe(true);

    expect(await store.setFeature("bg:auto-coverage", false)).toBe(true);
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", {
      disabled: [],
      enabled: ["bg:future-opt-in"],
    });
    expect(isFeatureEnabled("bg:auto-coverage", get(store))).toBe(false);
  });

  it("refuses to save while the block is unreadable, without calling Rust, and keeps opt-in off", async () => {
    const invoke = vi
      .fn()
      .mockResolvedValueOnce(
        answer({ unreadable: true, enabled: ["bg:auto-coverage"], error: "not an object" }),
      );
    const store = createFeatureStore({ invoke: invoke as never, storage: memoryStorage() });
    await store.load();
    expect(await store.save(["view:mavi"])).toBe(false);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(get(store)).toMatchObject({ unreadable: true, enabled: [], error: "not an object" });
    expect(isFeatureEnabled("bg:auto-coverage", get(store))).toBe(false);
    expect(isFeatureEnabled("bg:github-alerts", get(store))).toBe(true);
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
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", { disabled: ["view:mavi"] });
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
    expect(invoke).toHaveBeenLastCalledWith("cmd_features_save", { disabled: ["view:mavi", "bg:ci-watch"] });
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

  describe("one-time migration from legacy localStorage toggles", () => {
    it("transfers non-default legacy values to tools.json once and strips them from localStorage", async () => {
      const storage = memoryStorage({
        [LEGACY_INTERFACE_PREFS_KEY]: JSON.stringify({
          accent: "emerald",
          includeBetaUpdates: true,
          autoScanGithubAlerts: false,
          autoRunCoverage: true,
          checkForUpdates: true,
        }),
      });
      const invoke = vi
        .fn()
        .mockResolvedValueOnce(answer({ disabled: ["bg:ci-watch"], enabled: [] }))
        .mockImplementationOnce(async (_cmd: string, args: { disabled: string[]; enabled: string[] }) =>
          answer({ disabled: args.disabled, enabled: args.enabled }),
        )
        .mockResolvedValueOnce(
          answer({
            disabled: ["bg:ci-watch", "bg:github-alerts"],
            enabled: ["bg:auto-coverage", "bg:update-check"],
          }),
        );

      const store = createFeatureStore({ invoke: invoke as never, storage });
      await store.load();

      expect(invoke).toHaveBeenCalledTimes(2);
      expect(invoke).toHaveBeenNthCalledWith(2, "cmd_features_save", {
        disabled: ["bg:ci-watch", "bg:github-alerts"],
        enabled: ["bg:auto-coverage", "bg:update-check"],
      });
      expect(get(store)).toMatchObject({
        disabled: ["bg:ci-watch", "bg:github-alerts"],
        enabled: ["bg:auto-coverage", "bg:update-check"],
        loaded: true,
      });

      const remaining = JSON.parse(storage.getItem(LEGACY_INTERFACE_PREFS_KEY) ?? "{}");
      expect(remaining).toEqual({ accent: "emerald", includeBetaUpdates: true });
      expect("autoScanGithubAlerts" in remaining).toBe(false);
      expect("autoRunCoverage" in remaining).toBe(false);
      expect("checkForUpdates" in remaining).toBe(false);

      // A second load does not call cmd_features_save again.
      await store.load();
      expect(invoke).toHaveBeenCalledTimes(3);
      expect(invoke).toHaveBeenNthCalledWith(3, "cmd_features");
    });

    it("does not overwrite an unreadable tools.json or strip legacy localStorage keys", async () => {
      const original = JSON.stringify({
        autoScanGithubAlerts: false,
        autoRunCoverage: true,
        checkForUpdates: true,
      });
      const storage = memoryStorage({ [LEGACY_INTERFACE_PREFS_KEY]: original });
      const invoke = vi
        .fn()
        .mockResolvedValueOnce(answer({ unreadable: true, error: "bad json" }));

      const store = createFeatureStore({ invoke: invoke as never, storage });
      await store.load();

      expect(invoke).toHaveBeenCalledTimes(1);
      expect(invoke).not.toHaveBeenCalledWith("cmd_features_save", expect.anything());
      expect(storage.getItem(LEGACY_INTERFACE_PREFS_KEY)).toBe(original);
    });

    it("strips default-valued or corrupt legacy keys without calling cmd_features_save", async () => {
      const storage = memoryStorage({
        [LEGACY_INTERFACE_PREFS_KEY]: JSON.stringify({
          accent: "blue",
          autoScanGithubAlerts: true,
          autoRunCoverage: "yes",
          checkForUpdates: 1,
        }),
      });
      const invoke = vi.fn().mockResolvedValueOnce(answer());

      const store = createFeatureStore({ invoke: invoke as never, storage });
      await store.load();

      expect(invoke).toHaveBeenCalledTimes(1);
      expect(get(store).disabled).toEqual([]);
      expect(get(store).enabled).toEqual([]);
      expect(JSON.parse(storage.getItem(LEGACY_INTERFACE_PREFS_KEY) ?? "{}")).toEqual({
        accent: "blue",
      });
    });
  });
});
