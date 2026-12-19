import { get } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { interfaceStore } from "../stores/interfaceStore";
import {
  keymapStore,
  migrateLegacyKeymapOverrides,
  sanitizeUserKeysConfig,
  serializeKeymapStateToFile,
  type UserConfigSnapshot,
  type UserKeysConfig,
} from "../stores/keymapStore";

export const KEYBINDINGS_CHANGED_EVENT = "waylode:keybindings-changed";

export interface KeybindingsValidationResult {
  valid: boolean;
  errors: string[];
  keys?: UserKeysConfig;
}

/**
 * Validates raw `keybindings.json` text via the Tauri backend when running on
 * desktop, or with a local schema validator in web-only preview mode.
 */
export async function validateKeybindingsJson(raw: string): Promise<KeybindingsValidationResult> {
  if (isTauri()) {
    return invoke<KeybindingsValidationResult>("cmd_keybindings_validate", { raw });
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { valid: false, errors: ["Keybindings file root must be a JSON object."] };
    }
    const obj = parsed as Record<string, unknown>;
    if (obj.version !== undefined && (typeof obj.version !== "number" || obj.version < 1 || obj.version > 2)) {
      return { valid: false, errors: ["Unsupported keybindings schema version (expected 1..=2)."] };
    }
    if (obj.preset !== undefined && obj.preset !== "default" && obj.preset !== "vim-triage") {
      return { valid: false, errors: [`Unknown keymap preset "${String(obj.preset)}".`] };
    }
    return { valid: true, errors: [], keys: sanitizeUserKeysConfig(obj) };
  } catch (err) {
    return {
      valid: false,
      errors: [`Invalid JSON syntax: ${err instanceof Error ? err.message : String(err)}`],
    };
  }
}

/**
 * Initializes file-backed `~/.config/waylode/keybindings.json` sync in Tauri
 * desktop mode, migrating any legacy `localStorage` overrides on first run.
 * In web-only mode, migrates legacy `interfaceStore.keymapOverrides` into
 * `keymapStore` in `localStorage` without invoking Tauri IPC.
 */
export function initKeybindingsBridge(): () => void {
  const migrateLegacyInMemory = (): boolean => {
    const legacy = get(interfaceStore).keymapOverrides;
    if (!legacy || Object.keys(legacy).length === 0) return false;
    const { keys, migratedCount } = migrateLegacyKeymapOverrides(legacy, keymapStore.getState().keys);
    if (migratedCount > 0) {
      keymapStore.applyKeys(keys, { migrated: true });
      interfaceStore.resetKeymapOverrides();
      return true;
    }
    return false;
  };

  if (!isTauri()) {
    migrateLegacyInMemory();
    return () => {};
  }

  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  let writeChain: Promise<void> = Promise.resolve();

  const enqueueWrite = (
    keys: UserKeysConfig,
    options?: { force?: boolean; migrated?: boolean },
  ) => {
    writeChain = writeChain
      .then(async () => {
        if (disposed) return;
        const snap = await invoke<UserConfigSnapshot>("cmd_keybindings_write", {
          keys,
          force: options?.force ?? false,
          migrated: options?.migrated ?? false,
        });
        if (!disposed) {
          keymapStore.applySnapshot(snap);
        }
      })
      .catch(() => {
        // Backend refused (e.g. malformed file on disk); keep current in-memory state and errors.
      });
  };

  keymapStore.setPersistenceHandler(enqueueWrite);

  void (async () => {
    try {
      const stop = await listen<UserConfigSnapshot>(KEYBINDINGS_CHANGED_EVENT, (event) => {
        if (disposed || !event.payload) return;
        keymapStore.applySnapshot(event.payload);
      });
      if (disposed) {
        stop();
        return;
      }
      unlisten = stop;

      const snapshot = await invoke<UserConfigSnapshot>("cmd_keybindings_read");
      if (disposed) return;

      if (snapshot.file_exists) {
        keymapStore.applySnapshot(snapshot);
        // Clear legacy overrides once file-backed config is active so only one source exists.
        if (Object.keys(get(interfaceStore).keymapOverrides).length > 0) {
          interfaceStore.resetKeymapOverrides();
        }
      } else {
        // First run without keybindings.json on disk: migrate any localStorage overrides
        // (interfaceStore.keymapOverrides + waylode.keymap.v1) into keybindings.json.
        const hadLegacyInterface = migrateLegacyInMemory();
        const hadLocalKeymap = Boolean(globalThis.localStorage?.getItem("waylode.keymap.v1"));
        const fileDoc = serializeKeymapStateToFile(keymapStore.getState());
        enqueueWrite(fileDoc, { force: false, migrated: hadLegacyInterface || hadLocalKeymap });
      }
    } catch {
      // Fall back to localStorage state if IPC is unavailable.
    }
  })();

  return () => {
    disposed = true;
    keymapStore.setPersistenceHandler(null);
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  };
}
