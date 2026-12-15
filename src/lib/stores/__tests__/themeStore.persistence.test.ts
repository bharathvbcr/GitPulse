import { describe, it, expect, afterEach, vi } from "vitest";
import { get } from "svelte/store";
import { createThemeStore } from "../themeStore";

interface MediaList {
  matches: boolean;
  listener: (() => void) | null;
}

function installGlobals(storage: Record<string, string>) {
  const media: MediaList = { matches: true, listener: null };
  const storageListeners: Array<(event: { key: string | null; newValue: string | null }) => void> = [];
  const classToggle = vi.fn();
  const setItem = vi.fn((key: string, value: string) => {
    storage[key] = value;
  });
  const fakeWindow = {
    matchMedia: (_query: string) => ({
      get matches() {
        return media.matches;
      },
      addEventListener: (_type: string, cb: () => void) => {
        media.listener = cb;
      },
      removeEventListener: () => {},
      addListener: (cb: () => void) => {
        media.listener = cb;
      },
      removeListener: () => {},
    }),
    addEventListener: (type: string, cb: (event: { key: string | null; newValue: string | null }) => void) => {
      if (type === "storage") storageListeners.push(cb);
    },
    removeEventListener: () => {},
  };
  const fakeDocument = {
    documentElement: { classList: { toggle: classToggle } },
    startViewTransition: undefined,
  };
  const originals = {
    window: globalThis.window,
    document: globalThis.document,
    localStorage: globalThis.localStorage,
  };
  Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });
  Object.defineProperty(globalThis, "document", { value: fakeDocument, configurable: true });
  Object.defineProperty(globalThis, "localStorage", {
    value: {
      getItem: (key: string) => (key in storage ? storage[key] : null),
      setItem,
      removeItem: (key: string) => {
        delete storage[key];
      },
    },
    configurable: true,
  });
  return {
    classToggle,
    setItem,
    flipSystem: () => {
      media.matches = !media.matches;
      media.listener?.();
    },
    dispatchStorage: (key: string | null, newValue: string | null) => {
      for (const cb of storageListeners) cb({ key, newValue });
    },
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

describe("themeStore persistence", () => {
  it("does not rewrite stored 'system' when the OS theme flips", () => {
    const backing: Record<string, string> = {};
    const env = installGlobals(backing);
    try {
      const store = createThemeStore();
      expect(store.preference()).toBe("system");
      expect(get(store)).toBe("dark");

      env.flipSystem();
      expect(get(store)).toBe("light");
      // The runtime class flipped without a single localStorage write.
      expect(Object.keys(backing)).toEqual([]);

      env.flipSystem();
      expect(get(store)).toBe("dark");
      expect(Object.keys(backing)).toEqual([]);
    } finally {
      env.restore();
    }
  });

  it("persists explicit selections only", () => {
    const backing: Record<string, string> = {};
    const env = installGlobals(backing);
    try {
      const store = createThemeStore();
      store.setTheme("light");
      expect(backing.gitpulse_theme_preference).toBe("light");

      env.flipSystem();
      // An explicit light preference ignores OS flips entirely.
      expect(get(store)).toBe("light");
      expect(backing.gitpulse_theme_preference).toBe("light");

      store.setPreference("system");
      expect(backing.gitpulse_theme_preference).toBe("system");
    } finally {
      env.restore();
    }
  });

  it("syncs themeStore and documentElement classes across windows on storage events without writing localStorage", () => {
    const backing: Record<string, string> = {};
    const env = installGlobals(backing);
    try {
      const store = createThemeStore();
      env.classToggle.mockClear();
      env.setItem.mockClear();

      env.dispatchStorage("gitpulse_theme_preference", "light");
      expect(store.preference()).toBe("light");
      expect(get(store.preferenceState)).toBe("light");
      expect(get(store)).toBe("light");
      expect(env.classToggle).toHaveBeenCalledWith("dark", false);
      expect(env.classToggle).toHaveBeenCalledWith("light", true);
      expect(env.setItem).not.toHaveBeenCalled();

      // Null (key removed in another window) defaults back to "system" (dark OS in this fixture).
      env.classToggle.mockClear();
      env.dispatchStorage("gitpulse_theme_preference", null);
      expect(store.preference()).toBe("system");
      expect(get(store.preferenceState)).toBe("system");
      expect(get(store)).toBe("dark");
      expect(env.classToggle).toHaveBeenCalledWith("dark", true);
      expect(env.classToggle).toHaveBeenCalledWith("light", false);
      expect(env.setItem).not.toHaveBeenCalled();
    } finally {
      env.restore();
    }
  });

  it("ignores storage events for unrelated keys, invalid values, or unchanged preferences", () => {
    const backing: Record<string, string> = { gitpulse_theme_preference: "light" };
    const env = installGlobals(backing);
    try {
      const store = createThemeStore();
      env.classToggle.mockClear();
      env.setItem.mockClear();

      env.dispatchStorage("other_key", "dark");
      env.dispatchStorage("gitpulse_theme_preference", "sepia");
      env.dispatchStorage("gitpulse_theme_preference", "light");

      expect(store.preference()).toBe("light");
      expect(get(store)).toBe("light");
      expect(env.classToggle).not.toHaveBeenCalled();
      expect(env.setItem).not.toHaveBeenCalled();
    } finally {
      env.restore();
    }
  });
});
