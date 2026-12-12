import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

async function loadStoreWith(stored: unknown) {
  vi.resetModules();
  const data = new Map<string, string>();
  if (stored !== undefined) {
    data.set("gitpulse_interface_prefs", JSON.stringify(stored));
  }
  const localStorage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => {
      data.set(key, value);
    },
    removeItem: (key: string) => {
      data.delete(key);
    },
  };
  Object.defineProperty(globalThis, "window", {
    value: {
      localStorage,
      addEventListener: () => {},
      removeEventListener: () => {},
      matchMedia: () => ({
        matches: false,
        addEventListener: () => {},
        removeEventListener: () => {},
      }),
    },
    configurable: true,
  });
  const { interfaceStore } = await import("./interfaceStore");
  return { interfaceStore, data };
}

describe("interfaceStore defaultWorkspaceFolder", () => {
  it("defaults to null and persists valid folder paths", async () => {
    const { interfaceStore, data } = await loadStoreWith(undefined);
    expect(get(interfaceStore).defaultWorkspaceFolder).toBeNull();

    interfaceStore.setDefaultWorkspaceFolder("/Users/alex/Projects");
    expect(get(interfaceStore).defaultWorkspaceFolder).toBe("/Users/alex/Projects");

    interfaceStore.flush();
    const persisted = JSON.parse(data.get("gitpulse_interface_prefs") ?? "{}");
    expect(persisted.defaultWorkspaceFolder).toBe("/Users/alex/Projects");

    interfaceStore.setDefaultWorkspaceFolder(null);
    expect(get(interfaceStore).defaultWorkspaceFolder).toBeNull();
  });

  it("sanitizes invalid or control-character stored values to null", async () => {
    for (const bad of ["", "   ", 42, "/bad\0path", "/bad\npath"]) {
      const { interfaceStore } = await loadStoreWith({ defaultWorkspaceFolder: bad });
      expect(get(interfaceStore).defaultWorkspaceFolder).toBeNull();
    }
    const { interfaceStore } = await loadStoreWith({
      defaultWorkspaceFolder: "  /Users/alex/Projects  ",
    });
    expect(get(interfaceStore).defaultWorkspaceFolder).toBe("/Users/alex/Projects");
  });
});
