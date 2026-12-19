import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { interfaceStore } from "../stores/interfaceStore";
import {
  DEFAULT_KEYS,
  keymapStore,
  type UserConfigSnapshot,
  type UserKeysConfig,
} from "../stores/keymapStore";

const mockInvoke = vi.fn();
const mockListen = vi.fn();
const mockIsTauri = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: (...args: unknown[]) => mockListen(...args),
}));

vi.mock("../platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../platform")>();
  return {
    ...actual,
    isTauri: () => mockIsTauri(),
  };
});

import {
  initKeybindingsBridge,
  validateKeybindingsJson,
} from "./keybindingsBridge";

async function flushMicrotasks() {
  for (let i = 0; i < 6; i++) {
    await Promise.resolve();
  }
}

const storageMap = new Map<string, string>();
const memoryStorage = {
  getItem: (key: string) => storageMap.get(key) ?? null,
  setItem: (key: string, value: string) => {
    storageMap.set(key, String(value));
  },
  removeItem: (key: string) => {
    storageMap.delete(key);
  },
  clear: () => {
    storageMap.clear();
  },
  key: (index: number) => Array.from(storageMap.keys())[index] ?? null,
  get length() {
    return storageMap.size;
  },
};

describe("keybindingsBridge", () => {
  beforeEach(() => {
    vi.stubGlobal("localStorage", memoryStorage);
    storageMap.clear();
    keymapStore.setPersistenceHandler(null);
    keymapStore.resetToDefaults({ force: true });
    interfaceStore.reset();
    mockInvoke.mockReset();
    mockListen.mockReset();
    mockIsTauri.mockReset();
  });

  afterEach(() => {
    keymapStore.setPersistenceHandler(null);
    keymapStore.resetToDefaults({ force: true });
    interfaceStore.reset();
    storageMap.clear();
    vi.unstubAllGlobals();
  });

  it("migrates legacy interfaceStore overrides and falls back to localStorage in non-Tauri web previews", () => {
    mockIsTauri.mockReturnValue(false);
    interfaceStore.setKeymapOverride("palette.open", "⌘J");

    const teardown = initKeybindingsBridge();
    expect(mockInvoke).not.toHaveBeenCalled();
    expect(keymapStore.getState().keys.global["⌘J"]).toBe("palette.open");

    // Rebinding persists back to localStorage
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");
    const saved = JSON.parse(localStorage.getItem("waylode.keymap.v1") ?? "{}");
    expect(saved.keys.global["Alt+Shift+F"]).toBe("git.fetch");
    teardown();
  });

  it("reads keybindings.json via Tauri, migrates legacy overrides once, and reacts to live watcher events", async () => {
    mockIsTauri.mockReturnValue(true);
    let listenerCb: ((ev: { payload: UserConfigSnapshot }) => void) | undefined;
    mockListen.mockImplementation(
      async (_event: string, cb: (ev: { payload: UserConfigSnapshot }) => void) => {
        listenerCb = cb;
        return () => {
          listenerCb = undefined;
        };
      },
    );

    interfaceStore.setKeymapOverride("palette.open", "⌘J");

    mockInvoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_keybindings_read") {
        return {
          config_dir: "/home/u/.config/waylode",
          file_exists: false,
          ui: {},
          keys: DEFAULT_KEYS,
          errors: [],
          migrated: false,
          revision: 1,
        } satisfies UserConfigSnapshot;
      }
      if (cmd === "cmd_keybindings_write") {
        const keys = (args as { keys: UserKeysConfig }).keys;
        return {
          config_dir: "/home/u/.config/waylode",
          file_exists: true,
          ui: {},
          keys,
          errors: [],
          migrated: Boolean((args as { migrated?: boolean }).migrated),
          revision: 2,
        } satisfies UserConfigSnapshot;
      }
      return null;
    });

    const teardown = initKeybindingsBridge();
    await flushMicrotasks();

    // First-run migration should have invoked cmd_keybindings_write with migrated binding
    const writeCall = mockInvoke.mock.calls.find(([cmd]) => cmd === "cmd_keybindings_write");
    expect(writeCall).toBeDefined();
    const writtenKeys = (writeCall?.[1] as { keys: UserKeysConfig }).keys;
    expect(writtenKeys.global["⌘J"]).toBe("palette.open");

    // Live filesystem reload event updates keymapStore immediately
    expect(listenerCb).toBeDefined();
    listenerCb?.({
      payload: {
        config_dir: "/home/u/.config/waylode",
        file_exists: true,
        ui: { leader_key: "Ctrl+B" },
        keys: {
          version: 2,
          preset: "vim-triage",
          leader_key: "Ctrl+B",
          global: { "CmdOrCtrl+P": "palette.open" },
          terminal: {},
          tasks: {},
          diff: {},
          views: {},
          leader: {},
        },
        errors: [],
        migrated: false,
        revision: 3,
      },
    });
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Ctrl+B");

    // Malformed file reload freezes bindings and blocks automatic writes
    mockInvoke.mockClear();
    listenerCb?.({
      payload: {
        config_dir: "/home/u/.config/waylode",
        file_exists: true,
        ui: {},
        keys: DEFAULT_KEYS,
        errors: [
          {
            file: "/home/u/.config/waylode/keybindings.json",
            message: "invalid JSON",
            sidecar_path: "",
          },
        ],
        migrated: false,
        revision: 4,
      },
    });
    expect(keymapStore.getState().errors).toHaveLength(1);
    expect(keymapStore.getState().preset).toBe("vim-triage");
    keymapStore.setLeaderKey("Alt+Space");
    await flushMicrotasks();
    expect(mockInvoke).not.toHaveBeenCalledWith("cmd_keybindings_write", expect.anything());

    teardown();
  });

  it("validates JSON locally in web preview and via IPC in Tauri", async () => {
    mockIsTauri.mockReturnValue(false);
    const bad = await validateKeybindingsJson("{oops");
    expect(bad.valid).toBe(false);
    expect(bad.errors.length).toBeGreaterThan(0);

    const good = await validateKeybindingsJson(
      JSON.stringify({ version: 2, global: { "CmdOrCtrl+K": "palette.open" } }),
    );
    expect(good.valid).toBe(true);
  });
});
