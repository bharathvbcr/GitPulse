import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { createThemeStore, THEME_STORAGE_KEY, type Theme } from "./themeStore";

describe("themeStore cross-window synchronization", () => {
  beforeEach(() => {
    if (typeof localStorage !== "undefined") {
      localStorage.removeItem(THEME_STORAGE_KEY);
    }
  });

  it("broadcasts theme changes via emitTheme and applies external theme events without looping", () => {
    const emitted: Theme[] = [];
    const handlers: Array<(theme: Theme) => void> = [];

    const store = createThemeStore({
      tauri: true,
      emitTheme: (theme) => {
        emitted.push(theme);
      },
      listenTheme: async (handler) => {
        handlers.push(handler);
        return () => {};
      },
    });

    store.setTheme("light");
    expect(get(store)).toBe("light");
    expect(emitted).toEqual(["light"]);

    // Incoming event from another window updates resolved theme without re-broadcasting.
    handlers[0]?.("dark");
    expect(get(store)).toBe("dark");
    expect(emitted).toEqual(["light"]);
  });

  it("syncs preference changes arriving via window storage events without re-broadcasting", () => {
    const emitTheme = vi.fn();
    const store = createThemeStore({
      tauri: false,
      emitTheme,
    });

    store.setTheme("dark");
    expect(emitTheme).toHaveBeenCalledTimes(1);

    if (typeof window !== "undefined") {
      const storageEvent = new Event("storage") as StorageEvent;
      Object.defineProperty(storageEvent, "key", { value: THEME_STORAGE_KEY });
      Object.defineProperty(storageEvent, "newValue", { value: "light" });
      window.dispatchEvent(storageEvent);

      expect(get(store)).toBe("light");
      expect(store.preference()).toBe("light");
      expect(emitTheme).toHaveBeenCalledTimes(1);
    }
  });
});
