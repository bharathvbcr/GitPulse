import { describe, it, expect, vi } from "vitest";
import { get } from "svelte/store";
import { createThemeStore, themeStore } from "../themeStore";

describe("themeStore", () => {
  it("publishes preference changes even when the resolved color is unchanged", () => {
    themeStore.setPreference("system");
    const resolved = get(themeStore);
    const seen: string[] = [];
    const stop = themeStore.preferenceState.subscribe((value) => seen.push(value));
    themeStore.setPreference(resolved);
    expect(get(themeStore)).toBe(resolved);
    expect(seen).toEqual(["system", resolved]);
    stop();
  });
  it("toggles theme between dark and light", () => {
    themeStore.setTheme("dark");
    expect(get(themeStore)).toBe("dark");

    themeStore.toggle();
    expect(get(themeStore)).toBe("light");

    themeStore.toggle();
    expect(get(themeStore)).toBe("dark");
  });

  it("sets specific theme", () => {
    themeStore.setTheme("light");
    expect(get(themeStore)).toBe("light");
    themeStore.setTheme("dark");
    expect(get(themeStore)).toBe("dark");
  });

  it("follows an explicit system preference", () => {
    themeStore.setPreference("system");
    expect(["dark", "light"]).toContain(get(themeStore));
    expect(themeStore.preference()).toBe("system");
  });

  it("syncs preference and document classes from cross-window storage events without re-persisting", () => {
    const classes = new Set<string>();
    const storageListeners: Array<(event: StorageEvent) => void> = [];
    const setItem = vi.fn();
    let stored: string | null = "dark";

    const fakeWindow = {
      matchMedia: (query: string) => ({
        matches: query.includes("prefers-color-scheme: dark") ? false : false,
        addEventListener: () => {},
        removeEventListener: () => {},
      }),
      addEventListener: (type: string, cb: (event: StorageEvent) => void) => {
        if (type === "storage") storageListeners.push(cb);
      },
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
    const fakeStorage = {
      getItem: (key: string) => (key === "gitpulse_theme_preference" ? stored : null),
      setItem,
    };

    const origWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    const origDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
    const origStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");

    Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true, writable: true });
    Object.defineProperty(globalThis, "document", { value: fakeDocument, configurable: true, writable: true });
    Object.defineProperty(globalThis, "localStorage", { value: fakeStorage, configurable: true, writable: true });

    try {
      const store = createThemeStore();
      expect(get(store)).toBe("dark");
      expect([...classes]).toEqual(["dark"]);
      expect(storageListeners.length).toBe(1);

      // Ignore unrelated storage keys.
      storageListeners[0]({ key: "other_key", newValue: "light" } as StorageEvent);
      expect(get(store)).toBe("dark");

      // Apply light theme from another window without writing back to localStorage.
      stored = "light";
      storageListeners[0]({ key: "gitpulse_theme_preference", newValue: "light" } as StorageEvent);
      expect(store.preference()).toBe("light");
      expect(get(store.preferenceState)).toBe("light");
      expect(get(store)).toBe("light");
      expect([...classes]).toEqual(["light"]);
      expect(setItem).not.toHaveBeenCalled();

      // Switch to system (OS is light in fakeWindow) via storage event.
      stored = "system";
      storageListeners[0]({ key: "gitpulse_theme_preference", newValue: "system" } as StorageEvent);
      expect(store.preference()).toBe("system");
      expect(get(store.preferenceState)).toBe("system");
      expect(get(store)).toBe("light");
      expect([...classes]).toEqual(["light"]);
      expect(setItem).not.toHaveBeenCalled();
    } finally {
      if (origWindow) Object.defineProperty(globalThis, "window", origWindow);
      else Reflect.deleteProperty(globalThis, "window");
      if (origDocument) Object.defineProperty(globalThis, "document", origDocument);
      else Reflect.deleteProperty(globalThis, "document");
      if (origStorage) Object.defineProperty(globalThis, "localStorage", origStorage);
      else Reflect.deleteProperty(globalThis, "localStorage");
    }
  });
});
