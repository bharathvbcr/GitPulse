import { describe, it, expect, beforeEach, vi } from "vitest";
import { get } from "svelte/store";

const { emitMock, isTauriMock } = vi.hoisted(() => ({
  emitMock: vi.fn<(...args: unknown[]) => Promise<void>>(() => Promise.resolve()),
  isTauriMock: vi.fn<() => boolean>(() => false),
}));

vi.mock("@tauri-apps/api/event", () => ({
  emit: emitMock,
}));

vi.mock("../../platform", () => ({
  isTauri: isTauriMock,
}));

import { createThemeStore, themeStore } from "../themeStore";

describe("themeStore", () => {
  beforeEach(() => {
    emitMock.mockReset();
    emitMock.mockResolvedValue(undefined);
    isTauriMock.mockReset();
    isTauriMock.mockReturnValue(false);
  });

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

  it("emits waylode:theme-changed in Tauri on setTheme, toggle, and setPreference", () => {
    isTauriMock.mockReturnValue(true);

    // Initial store creation should not emit a spurious IPC event.
    const store = createThemeStore();
    expect(emitMock).not.toHaveBeenCalled();

    store.setTheme("light");
    expect(emitMock).toHaveBeenLastCalledWith("waylode:theme-changed", "light");

    store.toggle();
    expect(emitMock).toHaveBeenLastCalledWith("waylode:theme-changed", "dark");

    store.setPreference("system");
    expect(emitMock).toHaveBeenLastCalledWith("waylode:theme-changed", get(store));
    expect(emitMock).toHaveBeenCalledTimes(3);
  });

  it("does not emit waylode:theme-changed outside Tauri", () => {
    isTauriMock.mockReturnValue(false);

    themeStore.setTheme("light");
    themeStore.toggle();
    themeStore.setPreference("system");

    expect(emitMock).not.toHaveBeenCalled();
  });

  it("swallows emit rejections without interrupting local theme updates", async () => {
    isTauriMock.mockReturnValue(true);
    emitMock.mockRejectedValueOnce(new Error("webview closed"));

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);
    try {
      themeStore.setTheme("light");
      await new Promise((resolve) => setImmediate(resolve));
      await new Promise((resolve) => setImmediate(resolve));
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }

    expect(get(themeStore)).toBe("light");
    expect(unhandled).toEqual([]);
  });
});
