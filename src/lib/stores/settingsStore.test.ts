import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  EVENT_SETTINGS_CHANGED,
  collectLegacyLocalStorage,
  createSettingsStore,
  type SettingsExportPayload,
  type UserSettingsSnapshot,
} from "./settingsStore";

function memoryStorage(initial: Record<string, string>): Pick<Storage, "getItem"> {
  return {
    getItem(key: string) {
      return Object.prototype.hasOwnProperty.call(initial, key) ? initial[key] : null;
    },
  };
}

describe("collectLegacyLocalStorage", () => {
  it("extracts valid legacy keys and ignores malformed or unknown values", () => {
    const storage = memoryStorage({
      gitpulse_theme_preference: "dark",
      gitpulse_interface_prefs: JSON.stringify({ tabWidth: 4, density: "compact" }),
      "waylode.keymap.v1": JSON.stringify({ vimMode: true }),
      gitpulse_ai_model: JSON.stringify({ provider: "anthropic" }),
      "waylode.notifications.routing.v1": JSON.stringify({ desktopEnabled: false }),
      "waylode.terminal.splitRecipes.v1": JSON.stringify([{ id: "two-col" }]),
    });

    expect(collectLegacyLocalStorage(storage)).toEqual({
      gitpulse_theme_preference: "dark",
      gitpulse_interface_prefs: { tabWidth: 4, density: "compact" },
      "waylode.keymap.v1": { vimMode: true },
      gitpulse_ai_model: { provider: "anthropic" },
      "waylode.notifications.routing.v1": { desktopEnabled: false },
      "waylode.terminal.splitRecipes.v1": [{ id: "two-col" }],
    });
  });

  it("ignores invalid theme values and broken JSON", () => {
    const storage = memoryStorage({
      gitpulse_theme_preference: "neon",
      gitpulse_interface_prefs: "{not-json",
      "waylode.terminal.splitRecipes.v1": JSON.stringify({ notAnArray: true }),
    });
    expect(collectLegacyLocalStorage(storage)).toEqual({});
  });
});

describe("createSettingsStore", () => {
  it("loads settings.json, performs one-time legacy migration, and hydrates subscribers", async () => {
    let revision = 1;
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_settings_get") {
        const snap: UserSettingsSnapshot = {
          path: "/config/settings.json",
          settingsJson: JSON.stringify({ theme: { mode: "system" } }),
          revision,
          migrated: false,
        };
        return snap;
      }
      if (cmd === "cmd_settings_patch") {
        revision += 1;
        const patch = (args?.patch ?? {}) as Record<string, unknown>;
        const snap: UserSettingsSnapshot = {
          path: "/config/settings.json",
          settingsJson: JSON.stringify({
            theme: { mode: "dark" },
            legacyImported: Boolean(patch.legacyImport),
          }),
          revision,
          migrated: true,
        };
        return snap;
      }
      throw new Error(`Unexpected cmd: ${cmd}`);
    });

    const listeners = new Map<string, () => void>();
    const listenFn = vi.fn(async (event: string, cb: () => void) => {
      listeners.set(event, cb);
      return () => {
        listeners.delete(event);
      };
    });

    const store = createSettingsStore({
      invoke: invoke as never,
      listenFn: listenFn as never,
      storage: memoryStorage({ gitpulse_theme_preference: "dark" }),
      forceRuntime: true,
    });

    const hydrated: Array<Record<string, unknown>> = [];
    store.registerHydrator((settings) => hydrated.push(settings));

    const snap = await store.init();
    expect(snap?.migrated).toBe(true);
    expect(invoke).toHaveBeenCalledWith("cmd_settings_get");
    expect(invoke).toHaveBeenCalledWith("cmd_settings_patch", {
      patch: { legacyImport: { gitpulse_theme_preference: "dark" } },
    });
    expect(get(store).loaded).toBe(true);
    expect(get(store).path).toBe("/config/settings.json");
    expect(hydrated.at(-1)).toMatchObject({ theme: { mode: "dark" } });

    // Trigger external file watcher reload
    expect(listeners.has(EVENT_SETTINGS_CHANGED)).toBe(true);
    listeners.get(EVENT_SETTINGS_CHANGED)?.();
    await Promise.resolve();
    expect(invoke).toHaveBeenCalledTimes(3);

    store.dispose();
    expect(listeners.has(EVENT_SETTINGS_CHANGED)).toBe(false);
  });

  it("supports patchKey, reset, and exportJson", async () => {
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_settings_patch") {
        return {
          path: "/config/settings.json",
          settingsJson: JSON.stringify(args?.patch ?? {}),
          revision: 2,
          migrated: true,
        } satisfies UserSettingsSnapshot;
      }
      if (cmd === "cmd_settings_reset") {
        return {
          path: "/config/settings.json",
          settingsJson: JSON.stringify({ resetKeys: args?.keys ?? null }),
          revision: 3,
          migrated: true,
        } satisfies UserSettingsSnapshot;
      }
      if (cmd === "cmd_settings_export_json") {
        return {
          path: "/config/settings.json",
          json: '{\n  "schemaVersion": 1\n}\n',
          modifiedCount: 0,
          revision: 3,
        } satisfies SettingsExportPayload;
      }
      throw new Error(`Unexpected cmd: ${cmd}`);
    });

    const store = createSettingsStore({
      invoke: invoke as never,
      forceRuntime: true,
    });

    await store.patchKey("theme.mode", "light");
    expect(invoke).toHaveBeenCalledWith("cmd_settings_patch", {
      patch: { "theme.mode": "light" },
    });

    await store.reset(["theme.mode"]);
    expect(invoke).toHaveBeenCalledWith("cmd_settings_reset", {
      keys: ["theme.mode"],
    });

    await store.reset();
    expect(invoke).toHaveBeenCalledWith("cmd_settings_reset", {
      keys: null,
    });

    const exported = await store.exportJson();
    expect(exported?.path).toBe("/config/settings.json");
    expect(exported?.json).toContain("schemaVersion");
  });
});
