import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createThemeStore, THEME_STORAGE_KEY } from "./themeStore";
import type { AppearanceSnapshot, AppearanceStatePatch } from "../ui/appearance/appearanceState";

function makeSnapshot(overrides: Partial<AppearanceSnapshot> = {}): AppearanceSnapshot {
  return {
    seq: 1,
    themePreference: "light",
    resolvedTheme: "light",
    tokens: {
      accent: "blue",
      customAccent: "",
      fontUi: "",
      fontMono: "",
      density: "comfortable",
      radiusScale: 1,
      materialIntensityLight: 0,
      materialIntensityDark: 0,
      floatBlur: 34,
      fieldLevel: "vivid",
      fieldHue: 0,
      backdrop: "none",
      wallpaperIntensity: 1,
      wallpaperMotion: false,
      logoStyle: "mark",
      logoPalette: "default",
      customTheme: null,
      customThemeDark: null,
      customThemeLight: null,
    },
    nativeGlass: false,
    reduceTransparency: false,
    wallpaperRevision: 0,
    ...overrides,
  };
}

function installFakeDom() {
  const storage = new Map<string, string>();
  const classes = new Set<string>();
  const listeners = new Map<string, Array<(event: unknown) => void>>();

  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => {
      storage.set(key, value);
    },
    removeItem: (key: string) => {
      storage.delete(key);
    },
    clear: () => storage.clear(),
  });
  vi.stubGlobal("document", {
    documentElement: {
      classList: {
        toggle: (name: string, force?: boolean) => {
          const on = force ?? !classes.has(name);
          if (on) classes.add(name);
          else classes.delete(name);
          return on;
        },
        contains: (name: string) => classes.has(name),
      },
    },
  });
  vi.stubGlobal("window", {
    matchMedia: () => ({
      matches: true,
      addEventListener: () => {},
      removeEventListener: () => {},
    }),
    addEventListener: (type: string, handler: (event: unknown) => void) => {
      const list = listeners.get(type) ?? [];
      list.push(handler);
      listeners.set(type, list);
    },
    removeEventListener: (type: string, handler: (event: unknown) => void) => {
      const list = listeners.get(type) ?? [];
      listeners.set(
        type,
        list.filter((fn) => fn !== handler),
      );
    },
    dispatch: (type: string, event: unknown) => {
      for (const fn of listeners.get(type) ?? []) fn(event);
    },
  });

  return {
    storage,
    classes,
    dispatchStorage: (key: string, newValue: string) => {
      for (const fn of listeners.get("storage") ?? []) fn({ key, newValue });
    },
  };
}

describe("themeStore multi-window sync", () => {
  let dom: ReturnType<typeof installFakeDom>;

  beforeEach(() => {
    dom = installFakeDom();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("syncs remote waylode:appearance-changed events in Tauri without echoing back", async () => {
    let listener: ((snapshot: AppearanceSnapshot) => void) | null = null;
    const setState = vi.fn(async (patch: AppearanceStatePatch) =>
      makeSnapshot({
        seq: 1,
        themePreference: patch.themePreference ?? "dark",
        resolvedTheme: patch.resolvedTheme ?? "dark",
      }),
    );
    const getState = vi.fn(async () => makeSnapshot({ seq: 0, themePreference: "system", resolvedTheme: "dark" }));
    const subscribe = vi.fn(async (handler: (snapshot: AppearanceSnapshot) => void) => {
      listener = handler;
      return () => {};
    });

    const store = createThemeStore({ tauri: true, getState, setState, subscribe });
    await vi.waitFor(() => expect(setState).toHaveBeenCalledTimes(1));

    // Remote update with seq=2 updates store & DOM without calling setState again.
    listener!(makeSnapshot({ seq: 2, themePreference: "light", resolvedTheme: "light" }));
    expect(get(store)).toBe("light");
    expect(store.preference()).toBe("light");
    expect(dom.classes.has("light")).toBe(true);
    expect(setState).toHaveBeenCalledTimes(1);

    // Stale/out-of-order seq=1 is ignored.
    listener!(makeSnapshot({ seq: 1, themePreference: "dark", resolvedTheme: "dark" }));
    expect(get(store)).toBe("light");
    expect(store.preference()).toBe("light");
  });

  it("hydrates from Rust when seq > 0 on secondary window boot", async () => {
    const setState = vi.fn(async () => makeSnapshot({ seq: 5 }));
    const getState = vi.fn(async () =>
      makeSnapshot({ seq: 4, themePreference: "light", resolvedTheme: "light" }),
    );
    const subscribe = vi.fn(async () => () => {});

    const store = createThemeStore({ tauri: true, getState, setState, subscribe });
    await vi.waitFor(() => expect(get(store)).toBe("light"));
    expect(store.preference()).toBe("light");
    expect(setState).not.toHaveBeenCalled();
  });

  it("falls back to window storage events outside Tauri", () => {
    dom.storage.set(THEME_STORAGE_KEY, "dark");
    const store = createThemeStore({ tauri: false });
    expect(get(store)).toBe("dark");

    dom.storage.set(THEME_STORAGE_KEY, "light");
    dom.dispatchStorage(THEME_STORAGE_KEY, "light");
    expect(get(store)).toBe("light");
    expect(store.preference()).toBe("light");
  });
});
