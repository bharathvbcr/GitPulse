import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  INTERFACE_PREFS_STORAGE_KEY,
  createInterfaceStore,
} from "../interfaceStore";
import { createThemeStore } from "../themeStore";
import { createLayoutStore, STORAGE_KEY as LEGACY_SIDEBAR_KEY } from "../../sidebar/layoutStore";
import { PANEL_MODE_STORAGE_KEY } from "../../ui/panelMode";
import { LEGACY_THEME_STORAGE_KEY } from "../themeRuntime";

function installDomEnv(initial: Record<string, string>, prefersDark = true) {
  const backing: Record<string, string> = { ...initial };
  const classes = new Set<string>();
  const storage = {
    getItem: (key: string) => (key in backing ? backing[key] : null),
    setItem: (key: string, value: string) => {
      backing[key] = value;
    },
    removeItem: (key: string) => {
      delete backing[key];
    },
  };
  const fakeWindow = {
    localStorage: storage,
    matchMedia: (_query: string) => ({
      matches: prefersDark,
      addEventListener: () => {},
      removeEventListener: () => {},
    }),
    addEventListener: () => {},
    removeEventListener: () => {},
  };
  const fakeDocument = {
    documentElement: {
      classList: {
        toggle: (name: string, force: boolean) => {
          if (force) classes.add(name);
          else classes.delete(name);
        },
      },
    },
  };
  const originals = {
    window: globalThis.window,
    document: globalThis.document,
    localStorage: globalThis.localStorage,
  };
  Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, "document", { value: fakeDocument, configurable: true });
  Object.defineProperty(globalThis, "localStorage", { value: storage, configurable: true });
  return {
    backing,
    classes,
    storage,
    restore: () => {
      for (const [key, value] of Object.entries(originals)) {
        if (value === undefined) {
          delete (globalThis as Record<string, unknown>)[key];
        } else {
          Object.defineProperty(globalThis, key, { value, configurable: true });
        }
      }
    },
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("one-time localStorage migration into interfaceStore", () => {
  it("migrates theme preference, sidebar layout, and panel modes without data loss or flash of wrong theme, and removes legacy keys", () => {
    const env = installDomEnv(
      {
        [LEGACY_THEME_STORAGE_KEY]: "light",
        [LEGACY_SIDEBAR_KEY]: JSON.stringify({ width: 390, collapsed: true }),
        [PANEL_MODE_STORAGE_KEY]: JSON.stringify({ sidebar: "overlay", dock: "docked" }),
      },
      true, // OS prefers dark, but legacy preference is light
    );
    try {
      const store = createInterfaceStore();
      const prefs = get(store);
      expect(prefs.themePreference).toBe("light");
      expect(prefs.sidebarLayout).toEqual({ width: 390, collapsed: true });
      expect(prefs.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });

      // Synchronous first-paint class applied directly to documentElement (no dark flash).
      expect(get(store.resolvedTheme)).toBe("light");
      expect([...env.classes]).toEqual(["light"]);

      // Zero duplicate state across localStorage keys after migration.
      expect(env.backing[LEGACY_THEME_STORAGE_KEY]).toBeUndefined();
      expect(env.backing[LEGACY_SIDEBAR_KEY]).toBeUndefined();
      expect(env.backing[PANEL_MODE_STORAGE_KEY]).toBeUndefined();

      const persisted = JSON.parse(env.backing[INTERFACE_PREFS_STORAGE_KEY]);
      expect(persisted.themePreference).toBe("light");
      expect(persisted.sidebarLayout).toEqual({ width: 390, collapsed: true });
      expect(persisted.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });

      // Second startup reads the migrated values directly from gitpulse_interface_prefs.
      const reopened = createInterfaceStore();
      expect(get(reopened).themePreference).toBe("light");
      expect(get(reopened).sidebarLayout).toEqual({ width: 390, collapsed: true });
      expect(get(reopened).panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    } finally {
      env.restore();
    }
  });

  it("merges legacy keys into an existing gitpulse_interface_prefs blob without losing existing fields", () => {
    const env = installDomEnv({
      [INTERFACE_PREFS_STORAGE_KEY]: JSON.stringify({ zenMode: true, sidebarSide: "right" }),
      [LEGACY_THEME_STORAGE_KEY]: "light",
      [LEGACY_SIDEBAR_KEY]: JSON.stringify({ width: 410, collapsed: false }),
      [PANEL_MODE_STORAGE_KEY]: JSON.stringify({ sidebar: "docked", dock: "overlay" }),
    });
    try {
      const store = createInterfaceStore();
      const prefs = get(store);
      expect(prefs.zenMode).toBe(true);
      expect(prefs.sidebarSide).toBe("right");
      expect(prefs.themePreference).toBe("light");
      expect(prefs.sidebarLayout).toEqual({ width: 410, collapsed: false });
      expect(prefs.panelModes).toEqual({ sidebar: "docked", dock: "overlay" });
      expect(Object.keys(env.backing)).toEqual([INTERFACE_PREFS_STORAGE_KEY]);
    } finally {
      env.restore();
    }
  });

  it("keeps facades in lockstep with a shared interfaceStore and never writes legacy keys", () => {
    const env = installDomEnv({});
    try {
      const store = createInterfaceStore();
      const theme = createThemeStore(store);
      const layout = createLayoutStore(store);

      theme.setTheme("light");
      expect(get(store).themePreference).toBe("light");
      expect(get(theme)).toBe("light");

      layout.setWidthLive(420);
      expect(get(layout).width).toBe(420);
      expect(get(store).sidebarLayout.width).toBe(420);
      // setWidthLive does not write to storage (persisted width stays at default 360).
      expect(JSON.parse(env.backing[INTERFACE_PREFS_STORAGE_KEY]).sidebarLayout.width).toBe(360);

      layout.setWidth(420);
      expect(JSON.parse(env.backing[INTERFACE_PREFS_STORAGE_KEY]).sidebarLayout.width).toBe(420);
      expect(Object.keys(env.backing)).toEqual([INTERFACE_PREFS_STORAGE_KEY]);
    } finally {
      env.restore();
    }
  });
});
