import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../../repos/persist";

const KEY = "gitpulse_interface_prefs";

async function load(stored?: Record<string, unknown>) {
  const storage = memoryStorage(stored ? { [KEY]: JSON.stringify(stored) } : {});
  Object.defineProperty(globalThis, "window", {
    value: { localStorage: storage },
    configurable: true,
    writable: true,
  });
  vi.resetModules();
  const { interfaceStore } = await import("../interfaceStore");
  return { interfaceStore, storage };
}

describe("interfaceStore preferredEditor", () => {
  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  afterEach(() => {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  });

  it("defaults to auto", async () => {
    expect(get((await load()).interfaceStore).preferredEditor).toBe("auto");
    expect(get((await load({})).interfaceStore).preferredEditor).toBe("auto");
  });

  it("reads invalid values as auto while persisting all 11 presets and custom command templates", async () => {
    for (const bad of [
      "code",
      "vim",
      "/usr/bin/vim",
      "",
      1,
      null,
      true,
      ["zed"],
      "VSCODE",
      { custom: "" },
      { custom: "  " },
    ]) {
      expect(get((await load({ preferredEditor: bad })).interfaceStore).preferredEditor).toBe(
        "auto",
      );
    }
    for (const good of [
      "auto",
      "vscode",
      "antigravity",
      "cursor",
      "zed",
      "neovim",
      "helix",
      "emacs",
      "jetbrains",
      "sublime",
      "windsurf",
    ]) {
      expect(get((await load({ preferredEditor: good })).interfaceStore).preferredEditor).toBe(
        good,
      );
    }
    expect(
      get((await load({ preferredEditor: { custom: "  nvim +{line} {file}  " } })).interfaceStore)
        .preferredEditor,
    ).toEqual({ custom: "nvim +{line} {file}" });
  });

  it("persists preset and custom template changes and restores the default on reset", async () => {
    const { interfaceStore, storage } = await load();
    interfaceStore.setPreferredEditor("helix");
    expect(get(interfaceStore).preferredEditor).toBe("helix");
    interfaceStore.setPreferredEditor({ custom: "nvim +{line} {file}" });
    expect(get(interfaceStore).preferredEditor).toEqual({ custom: "nvim +{line} {file}" });
    interfaceStore.flush();
    expect(JSON.parse(storage.getItem(KEY) ?? "{}").preferredEditor).toEqual({
      custom: "nvim +{line} {file}",
    });
    interfaceStore.reset();
    expect(get(interfaceStore).preferredEditor).toBe("auto");
  });
});
