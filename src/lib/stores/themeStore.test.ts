import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppearanceSnapshot } from "../desktop/appearanceSync";

const invokeMock = vi.fn();
const listenMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

describe("themeStore multi-window appearance sync", () => {
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const originalDocument = Object.getOwnPropertyDescriptor(globalThis, "document");

  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
    vi.resetModules();
  });

  afterEach(() => {
    if (originalWindow) Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
    if (originalLocalStorage) Object.defineProperty(globalThis, "localStorage", originalLocalStorage);
    else Reflect.deleteProperty(globalThis, "localStorage");
    if (originalDocument) Object.defineProperty(globalThis, "document", originalDocument);
    else Reflect.deleteProperty(globalThis, "document");
  });

  it("hydrates from Rust cmd_get_appearance and applies waylode:appearance-changed with monotonic seq ordering", async () => {
    let listener: ((event: { payload: AppearanceSnapshot }) => void) | undefined;
    const unlisten = vi.fn();
    listenMock.mockImplementation(async (_name: string, cb: (event: { payload: AppearanceSnapshot }) => void) => {
      listener = cb;
      return unlisten;
    });
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_get_appearance") {
        return {
          themePreference: "light",
          resolvedTheme: "light",
          seq: 5,
        } satisfies AppearanceSnapshot;
      }
      return null;
    });

    const storage = new Map<string, string>();
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem: (k: string) => storage.get(k) ?? null,
        setItem: (k: string, v: string) => storage.set(k, v),
        removeItem: (k: string) => storage.delete(k),
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, "window", {
      value: {
        __TAURI_INTERNALS__: {},
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        matchMedia: () => ({ matches: false, addEventListener: vi.fn(), removeEventListener: vi.fn() }),
      },
      configurable: true,
    });

    const { themeStore } = await import("./themeStore");
    const stop = themeStore.connectNativeSync();
    await new Promise((r) => setTimeout(r, 10));

    expect(get(themeStore)).toBe("light");
    expect(listenMock).toHaveBeenCalledWith("waylode:appearance-changed", expect.any(Function));

    // Stale seq (<= 5) must be ignored.
    listener?.({ payload: { themePreference: "dark", resolvedTheme: "dark", seq: 4 } });
    expect(get(themeStore)).toBe("light");

    // Newer seq (> 5) updates the store.
    listener?.({ payload: { themePreference: "dark", resolvedTheme: "dark", seq: 6 } });
    expect(get(themeStore)).toBe("dark");

    stop();
  });

  it("retains localStorage fallback when running outside Tauri", async () => {
    const storage = new Map<string, string>([["gitpulse_theme_preference", "light"]]);
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem: (k: string) => storage.get(k) ?? null,
        setItem: (k: string, v: string) => storage.set(k, v),
        removeItem: (k: string) => storage.delete(k),
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, "window", {
      value: {
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        matchMedia: () => ({ matches: false, addEventListener: vi.fn(), removeEventListener: vi.fn() }),
      },
      configurable: true,
    });

    const { themeStore } = await import("./themeStore");
    expect(get(themeStore)).toBe("light");
    themeStore.setTheme("dark");
    expect(get(themeStore)).toBe("dark");
    expect(storage.get("gitpulse_theme_preference")).toBe("dark");
    expect(invokeMock).not.toHaveBeenCalled();
  });
});
