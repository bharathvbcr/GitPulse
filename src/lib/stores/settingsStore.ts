/**
 * Unified frontend client & reactive projection for `<config_dir>/settings.json`.
 *
 * Rust (`src-tauri/src/settings/mod.rs`) is the single source of truth on disk.
 * Individual Svelte stores (`themeStore`, `interfaceStore`, `keymapStore`,
 * `harnessStore`, `notificationRoutingStore`, `splitRecipesStore`) keep a
 * synchronous `localStorage` boot cache for zero-flash first paint, then
 * hydrate from and write through this store.
 */

import { writable, get, type Readable } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke as defaultInvoke } from "../ipc/invoke";

/** Tauri event emitted by `src-tauri/src/settings/watcher.rs` and settings commands. */
export const EVENT_SETTINGS_CHANGED = "settings-changed";

/** Wire mirror of Rust `settings::UserSettingsSnapshot`. */
export interface UserSettingsSnapshot {
  path: string;
  settingsJson: string;
  revision: number;
  migrated: boolean;
}

/** Wire mirror of Rust `settings::SettingsExportPayload`. */
export interface SettingsExportPayload {
  path: string;
  json: string;
  modifiedCount: number;
  revision: number;
}

export interface SettingsStoreState {
  path: string;
  settings: Record<string, unknown>;
  revision: number;
  migrated: boolean;
  loaded: boolean;
  error: string | null;
}

export interface LegacyLocalStorageSnapshot {
  gitpulse_theme_preference?: string;
  gitpulse_interface_prefs?: Record<string, unknown>;
  "waylode.keymap.v1"?: Record<string, unknown>;
  gitpulse_ai_model?: unknown;
  "waylode.notifications.routing.v1"?: Record<string, unknown>;
  "waylode.terminal.splitRecipes.v1"?: unknown[];
}

type InvokeFn = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
type HydrationHandler = (settings: Record<string, unknown>) => void;

const LEGACY_KEYS = [
  "gitpulse_theme_preference",
  "gitpulse_interface_prefs",
  "waylode.keymap.v1",
  "gitpulse_ai_model",
  "waylode.notifications.routing.v1",
  "waylode.terminal.splitRecipes.v1",
] as const;

function parseJsonSafe(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

/**
 * Reads all legacy `localStorage` keys that are being absorbed into
 * `<config_dir>/settings.json` for one-time idempotent migration.
 */
export function collectLegacyLocalStorage(
  storage: Pick<Storage, "getItem"> | null | undefined =
    typeof globalThis !== "undefined" ? globalThis.localStorage : undefined,
): LegacyLocalStorageSnapshot {
  const out: LegacyLocalStorageSnapshot = {};
  if (!storage) return out;
  for (const key of LEGACY_KEYS) {
    try {
      const raw = storage.getItem(key);
      if (raw === null || raw === "") continue;
      if (key === "gitpulse_theme_preference") {
        if (raw === "system" || raw === "light" || raw === "dark") {
          out.gitpulse_theme_preference = raw;
        }
        continue;
      }
      const parsed = parseJsonSafe(raw);
      if (parsed === null) continue;
      if (key === "gitpulse_interface_prefs" && typeof parsed === "object" && !Array.isArray(parsed)) {
        out.gitpulse_interface_prefs = parsed as Record<string, unknown>;
      } else if (key === "waylode.keymap.v1" && typeof parsed === "object" && !Array.isArray(parsed)) {
        out["waylode.keymap.v1"] = parsed as Record<string, unknown>;
      } else if (key === "gitpulse_ai_model") {
        out.gitpulse_ai_model = parsed;
      } else if (
        key === "waylode.notifications.routing.v1" &&
        typeof parsed === "object" &&
        !Array.isArray(parsed)
      ) {
        out["waylode.notifications.routing.v1"] = parsed as Record<string, unknown>;
      } else if (key === "waylode.terminal.splitRecipes.v1" && Array.isArray(parsed)) {
        out["waylode.terminal.splitRecipes.v1"] = parsed;
      }
    } catch {
      // Ignore restricted storage environments.
    }
  }
  return out;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export interface SettingsStore extends Readable<SettingsStoreState> {
  /** Registers a projection store callback invoked whenever Rust settings load or change. */
  registerHydrator(handler: HydrationHandler): () => void;
  /** Loads `settings.json`, runs one-time idempotent legacy migration if needed, and starts listening for file-watcher events. */
  init(): Promise<UserSettingsSnapshot | null>;
  /** Reloads `settings.json` from Rust and re-hydrates all registered stores. */
  reload(): Promise<UserSettingsSnapshot | null>;
  /** Patches one canonical key or nested object atomically in `settings.json`. */
  patch(patch: Record<string, unknown>): Promise<UserSettingsSnapshot | null>;
  /** Convenience helper to patch a single canonical dotted key (e.g. `"theme.mode"`). */
  patchKey(key: string, value: unknown): Promise<UserSettingsSnapshot | null>;
  /** Resets specific canonical keys (or all settings when `keys` is omitted/empty). */
  reset(keys?: string[]): Promise<UserSettingsSnapshot | null>;
  /** Exports the canonical pretty-printed `settings.json` document and file path. */
  exportJson(): Promise<SettingsExportPayload | null>;
  /** Stops the file-watcher listener (used in cleanup/tests). */
  dispose(): void;
}

export function createSettingsStore(deps: {
  invoke?: InvokeFn;
  storage?: Pick<Storage, "getItem"> | null;
  listenFn?: typeof listen;
  forceRuntime?: boolean;
} = {}): SettingsStore {
  const invoke = deps.invoke ?? defaultInvoke;
  const listenFn = deps.listenFn ?? listen;
  const state = writable<SettingsStoreState>({
    path: "",
    settings: {},
    revision: 0,
    migrated: false,
    loaded: false,
    error: null,
  });

  const hydrators = new Set<HydrationHandler>();
  let unlisten: UnlistenFn | null = null;
  let isHydrating = false;

  function canCallIpc(): boolean {
    return deps.forceRuntime === true || isTauriRuntime();
  }

  function applySnapshot(snap: UserSettingsSnapshot) {
    const parsed = parseJsonSafe(snap.settingsJson || "{}");
    const nextSettings =
      parsed && typeof parsed === "object" && !Array.isArray(parsed)
        ? (parsed as Record<string, unknown>)
        : {};
    state.set({
      path: snap.path,
      settings: nextSettings,
      revision: snap.revision,
      migrated: snap.migrated,
      loaded: true,
      error: null,
    });
    if (isHydrating) return;
    isHydrating = true;
    try {
      for (const handler of hydrators) {
        try {
          handler(nextSettings);
        } catch {
          // Keep hydrating remaining stores if one fails.
        }
      }
    } finally {
      isHydrating = false;
    }
  }

  async function reload(): Promise<UserSettingsSnapshot | null> {
    if (!canCallIpc()) return null;
    try {
      const snap = await invoke<UserSettingsSnapshot>("cmd_settings_get");
      applySnapshot(snap);
      return snap;
    } catch (err) {
      state.update((s) => ({
        ...s,
        error: err instanceof Error ? err.message : String(err),
      }));
      return null;
    }
  }

  async function patch(payload: Record<string, unknown>): Promise<UserSettingsSnapshot | null> {
    if (!canCallIpc() || isHydrating) return null;
    try {
      const snap = await invoke<UserSettingsSnapshot>("cmd_settings_patch", { patch: payload });
      applySnapshot(snap);
      return snap;
    } catch (err) {
      state.update((s) => ({
        ...s,
        error: err instanceof Error ? err.message : String(err),
      }));
      return null;
    }
  }

  async function reset(keys?: string[]): Promise<UserSettingsSnapshot | null> {
    if (!canCallIpc()) return null;
    try {
      const snap = await invoke<UserSettingsSnapshot>("cmd_settings_reset", {
        keys: keys && keys.length > 0 ? keys : null,
      });
      applySnapshot(snap);
      return snap;
    } catch (err) {
      state.update((s) => ({
        ...s,
        error: err instanceof Error ? err.message : String(err),
      }));
      return null;
    }
  }

  async function exportJson(): Promise<SettingsExportPayload | null> {
    if (!canCallIpc()) return null;
    try {
      return await invoke<SettingsExportPayload>("cmd_settings_export_json");
    } catch (err) {
      state.update((s) => ({
        ...s,
        error: err instanceof Error ? err.message : String(err),
      }));
      return null;
    }
  }

  async function init(): Promise<UserSettingsSnapshot | null> {
    if (!canCallIpc()) return null;
    if (!unlisten) {
      try {
        unlisten = await listenFn(EVENT_SETTINGS_CHANGED, () => {
          void reload();
        });
      } catch {
        // Non-fatal in headless / test environments without event bus.
      }
    }
    const snap = await reload();
    if (!snap) return null;
    if (!snap.migrated) {
      const legacy = collectLegacyLocalStorage(deps.storage);
      const patched = await patch({ legacyImport: legacy });
      return patched ?? snap;
    }
    return snap;
  }

  return {
    subscribe: state.subscribe,
    registerHydrator(handler: HydrationHandler) {
      hydrators.add(handler);
      const current = get(state);
      if (current.loaded) {
        handler(current.settings);
      }
      return () => {
        hydrators.delete(handler);
      };
    },
    init,
    reload,
    patch,
    patchKey: (key: string, value: unknown) => patch({ [key]: value }),
    reset,
    exportJson,
    dispose() {
      if (unlisten) {
        unlisten();
        unlisten = null;
      }
    },
  };
}

export const settingsStore = createSettingsStore();
