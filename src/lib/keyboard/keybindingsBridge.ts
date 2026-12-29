import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import {
  keymapStore,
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
    if (
      obj.preset !== undefined &&
      obj.preset !== "default" &&
      obj.preset !== "vim-triage" &&
      obj.preset !== "git-keyboard"
    ) {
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
 * desktop mode, migrating any existing `localStorage` keybindings on first run.
 * In web-only mode, relies on `keymapStore`'s `localStorage` persistence without
 * invoking Tauri IPC.
 */
export function initKeybindingsBridge(): () => void {
  if (!isTauri()) {
    return () => {};
  }

  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  let writeChain: Promise<unknown> = Promise.resolve();

  const enqueueWrite = (
    keys: UserKeysConfig,
    options?: { force?: boolean; migrated?: boolean },
  ): Promise<boolean> => {
    const write = writeChain
      .then(async () => {
        if (disposed) return false;
        const snap = await invoke<UserConfigSnapshot>("cmd_keybindings_write", {
          keys,
          force: options?.force ?? false,
          migrated: options?.migrated ?? false,
        });
        if (!disposed) {
          keymapStore.applySnapshot(snap);
        }
        return (snap.errors ?? []).length === 0;
      })
      // Backend refused (e.g. malformed file on disk); keep current in-memory state and errors.
      .catch(() => false);
    writeChain = write;
    return write;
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
      } else {
        // First run without keybindings.json on disk: migrate any localStorage
        // overrides (waylode.keymap.v1) into keybindings.json.
        const hadLocalKeymap = Boolean(globalThis.localStorage?.getItem("waylode.keymap.v1"));
        const fileDoc = serializeKeymapStateToFile(keymapStore.getState());
        void enqueueWrite(fileDoc, { force: false, migrated: hadLocalKeymap });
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
