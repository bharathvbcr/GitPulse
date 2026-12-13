import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  appearancePrefsFromSnapshot,
  isAppearanceSnapshot,
  resolveAppearanceTheme,
  type AppearanceSnapshot,
} from "./appearanceState";
import { planAppearance, writeAppearance } from "./apply";
import { installWallpaperSync, WALLPAPER_REVISION_KEY } from "./wallpaperStore";

function sampleSnapshot(overrides: Partial<AppearanceSnapshot> = {}): AppearanceSnapshot {
  return {
    seq: 2,
    themePreference: "system",
    resolvedTheme: "light",
    tokens: {
      accent: "violet",
      customAccent: "",
      fontUi: "Inter",
      fontMono: "JetBrains Mono",
      density: "compact",
      radiusScale: 1.25,
      materialIntensityLight: 0.5,
      materialIntensityDark: 0.4,
      floatBlur: 24,
      fieldLevel: "subtle",
      fieldHue: 30,
      backdrop: "none",
      wallpaperIntensity: 1,
      wallpaperMotion: false,
      logoStyle: "lode-compass",
      logoPalette: "gilded",
      customTheme: null,
      customThemeDark: null,
      customThemeLight: null,
    },
    nativeGlass: true,
    reduceTransparency: true,
    wallpaperRevision: 3,
    ...overrides,
  };
}

describe("appearanceState read-only authority helpers", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("validates wire snapshots and rejects malformed objects", () => {
    expect(isAppearanceSnapshot(sampleSnapshot())).toBe(true);
    expect(isAppearanceSnapshot(null)).toBe(false);
    expect(isAppearanceSnapshot({ seq: "bad" })).toBe(false);
  });

  it("hydrates AppearancePrefs and writes CSS variables without importing interfaceStore", () => {
    const snapshot = sampleSnapshot();
    const prefs = appearancePrefsFromSnapshot(snapshot);
    const plan = planAppearance(prefs, { theme: "light", nativeMaterial: true });

    const style = new Map<string, string>();
    const attrs = new Map<string, string>();
    writeAppearance(plan, {
      style: {
        setProperty: (k, v) => style.set(k, v),
        removeProperty: (k) => style.delete(k),
      },
      setAttribute: (k, v) => attrs.set(k, v),
      removeAttribute: (k) => attrs.delete(k),
    });

    expect(style.get("--gp-font-ui")).toContain("Inter");
    expect(style.get("--gp-radius-scale")).toBe("1.25");
    expect(attrs.get("data-density")).toBe("compact");
    expect(plan.transparencyReduced).toBe(true);
    expect(prefs.logoStyle).toBe("lode-compass");
    expect(prefs.logoPalette).toBe("gilded");
  });

  it("resolves theme-system using matchMedia on light and dark desktops", () => {
    vi.stubGlobal("window", {
      matchMedia: vi.fn().mockReturnValue({ matches: false }),
    });
    expect(resolveAppearanceTheme("system", "dark")).toBe("light");

    vi.stubGlobal("window", {
      matchMedia: vi.fn().mockReturnValue({ matches: true }),
    });
    expect(resolveAppearanceTheme("system", "light")).toBe("dark");
    expect(resolveAppearanceTheme("light")).toBe("light");
    expect(resolveAppearanceTheme("dark")).toBe("dark");
  });

  it("keeps StatusApp.svelte free of interfaceStore.ts and cmd_set_appearance_state imports", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const statusApp = readFileSync(join(here, "../../desktop/StatusApp.svelte"), "utf8");
    const appearanceStateSrc = readFileSync(join(here, "appearanceState.ts"), "utf8");
    expect(statusApp).not.toContain("interfaceStore");
    expect(statusApp).not.toContain("appearanceSync");
    expect(statusApp).not.toContain("waylode:theme-changed");
    expect(appearanceStateSrc).not.toContain("cmd_set_appearance_state");
    expect(appearanceStateSrc).not.toContain("interfaceStore");
  });
});

describe("wallpaperStore multi-window sync", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("reloads IndexedDB when Tauri wallpaperRevision advances", async () => {
    let listener: ((snapshot: { readonly wallpaperRevision: number }) => void) | null = null;
    const reload = vi.fn(async () => {});
    const stop = installWallpaperSync({
      tauri: true,
      getState: async () => ({ wallpaperRevision: 1 }),
      subscribe: async (handler) => {
        listener = handler;
        return () => {};
      },
      reload,
    });
    await vi.waitFor(() => expect(listener).not.toBeNull());

    listener!({ wallpaperRevision: 2 });
    expect(reload).toHaveBeenCalledTimes(1);
    // Duplicate revision does not trigger a redundant reload.
    listener!({ wallpaperRevision: 2 });
    expect(reload).toHaveBeenCalledTimes(1);
    listener!({ wallpaperRevision: 3 });
    expect(reload).toHaveBeenCalledTimes(2);
    stop();
  });

  it("reloads on window storage event outside Tauri", () => {
    const listeners: Array<(event: { key: string | null }) => void> = [];
    vi.stubGlobal("window", {
      addEventListener: (_type: string, handler: (event: { key: string | null }) => void) => {
        listeners.push(handler);
      },
      removeEventListener: (_type: string, handler: (event: { key: string | null }) => void) => {
        const idx = listeners.indexOf(handler);
        if (idx >= 0) listeners.splice(idx, 1);
      },
    });
    const reload = vi.fn(async () => {});
    const stop = installWallpaperSync({ tauri: false, reload });
    for (const fn of listeners) fn({ key: WALLPAPER_REVISION_KEY });
    expect(reload).toHaveBeenCalledTimes(1);
    stop();
  });
});
