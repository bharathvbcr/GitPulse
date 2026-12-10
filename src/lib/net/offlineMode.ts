/**
 * Frontend <-> Rust synchronization for global offline mode.
 *
 * Honors `WAYLODE_OFFLINE=1` at process startup (reported by Rust via
 * `cmd_get_offline_mode`) and pushes `interfaceStore.offlineMode` updates to
 * Rust via `cmd_set_offline_mode` so all outbound Rust network clients fail
 * fast when offline mode is enabled.
 */
import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { interfaceStore } from "../stores/interfaceStore";

/** Registered backend commands; module-level literals for check-ipc-contract. */
export const GET_OFFLINE_MODE_COMMAND = "cmd_get_offline_mode";
export const SET_OFFLINE_MODE_COMMAND = "cmd_set_offline_mode";

export interface OfflineModeStatus {
  offline: boolean;
  forcedByEnv: boolean;
}

const forcedByEnvStore = writable(false);

/** True when `WAYLODE_OFFLINE=1` forced offline mode for this process. */
export const offlineForcedByEnv = { subscribe: forcedByEnvStore.subscribe };

/** Returns true when offline mode is active (either by preference or env var). */
export function isOfflineMode(): boolean {
  return get(forcedByEnvStore) || get(interfaceStore).offlineMode;
}

/**
 * Syncs offline mode with Rust on startup and subscribes to future changes.
 * Returns an unsubscribe callback.
 */
export function initOfflineModeSync(): () => void {
  let lastPushed: boolean | null = null;

  const pushToBackend = (enabled: boolean) => {
    if (lastPushed === enabled) return;
    lastPushed = enabled;
    void invoke<OfflineModeStatus>(SET_OFFLINE_MODE_COMMAND, { enabled })
      .then((status) => {
        if (status && typeof status.forcedByEnv === "boolean") {
          forcedByEnvStore.set(status.forcedByEnv);
        }
      })
      .catch(() => {
        // Non-Tauri test environments have no IPC bridge; keep local state.
      });
  };

  void invoke<OfflineModeStatus>(GET_OFFLINE_MODE_COMMAND)
    .then((status) => {
      if (status?.forcedByEnv) {
        forcedByEnvStore.set(true);
        if (!get(interfaceStore).offlineMode) {
          interfaceStore.setOfflineMode(true);
        }
        lastPushed = true;
      } else {
        pushToBackend(get(interfaceStore).offlineMode);
      }
    })
    .catch(() => {
      pushToBackend(get(interfaceStore).offlineMode);
    });

  return interfaceStore.subscribe((prefs) => {
    pushToBackend(prefs.offlineMode);
  });
}

/** Test seam: reset env-forced state. */
export function resetOfflineModeForTests(): void {
  forcedByEnvStore.set(false);
}
