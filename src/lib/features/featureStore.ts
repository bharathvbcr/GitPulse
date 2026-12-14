import { writable, get, type Readable } from "svelte/store";
import { listen } from "@tauri-apps/api/event";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { browserStorage, type StorageLike } from "../repos/persist";
import { reconcileDisabled, unknownDisabled, withFeatureState } from "./clamp";

/** Last-known copy for the first synchronous render; Rust stays the owner. */
export const FEATURES_CACHE_KEY = "waylode_features_cache_v1";
export const FEATURES_CHANGED_EVENT = "waylode:features-changed";

/** What `cmd_features` and `cmd_features_save` answer (camelCase on the wire). */
export interface FeaturesView {
  disabled: string[];
  unreadable: boolean;
  error: string | null;
  knownBackground: string[];
}

export interface FeatureState {
  /** Known, non-pinned ids that are off. The only list the doors read. */
  disabled: readonly string[];
  /** Ids this build does not know; kept so a save does not drop them. */
  unknown: readonly string[];
  /** The `features` block could not be read: everything is on, saves are refused. */
  unreadable: boolean;
  /** The block's fault, or the last failed load or save. */
  error: string | null;
  /** True once Rust has answered this session. */
  loaded: boolean;
}

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

export interface FeatureStoreDeps {
  invoke?: Invoke;
  storage?: StorageLike | null;
}

function readCache(storage: StorageLike | null): string[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(FEATURES_CACHE_KEY);
    return raw === null ? [] : reconcileDisabled(JSON.parse(raw));
  } catch {
    return [];
  }
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export interface FeatureStore extends Readable<FeatureState> {
  /** Reads Rust's answer and replaces the state (and the cache) with it. */
  load(): Promise<void>;
  /** Writes the user's disabled set; resolves false when it was refused. */
  save(disabled: readonly string[]): Promise<boolean>;
  /**
   * Turns one feature on or off against the set as it stands when the write
   * runs, so quick toggles in different panes never drop one another.
   */
  setFeature(id: string, on: boolean): Promise<boolean>;
}

export function createFeatureStore(deps: FeatureStoreDeps = {}): FeatureStore {
  const invoke: Invoke = deps.invoke ?? defaultInvoke;
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;
  const state = writable<FeatureState>({
    disabled: readCache(storage),
    unknown: [],
    unreadable: false,
    error: null,
    loaded: false,
  });

  /** Applies a Rust answer; the cache is written only from here. */
  function adopt(view: FeaturesView) {
    const disabled = reconcileDisabled(view.disabled);
    state.set({
      disabled,
      unknown: unknownDisabled(view.disabled),
      unreadable: view.unreadable === true,
      error: typeof view.error === "string" ? view.error : null,
      loaded: true,
    });
    try {
      storage?.setItem(FEATURES_CACHE_KEY, JSON.stringify(disabled));
    } catch {
      // The copy only speeds the first paint; Rust is still the owner.
    }
  }

  /**
   * Loads and saves run one at a time, in the order they were asked: two
   * answers in flight could otherwise land out of order, and an older read
   * would undo a newer save until the next load.
   */
  let queue: Promise<unknown> = Promise.resolve();
  function serial<T>(run: () => Promise<T>): Promise<T> {
    const next = queue.then(run, run);
    queue = next.catch(() => undefined);
    return next;
  }

  const load = () =>
    serial(async () => {
      try {
        adopt(await invoke<FeaturesView>("cmd_features"));
      } catch (error) {
        state.update((current) => ({ ...current, error: message(error) }));
      }
    });

  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== FEATURES_CACHE_KEY) return;
      const cached = readCache(storage);
      state.update((current) => ({ ...current, disabled: cached }));
    });
  }

  if (isTauri()) {
    try {
      const result = listen(FEATURES_CHANGED_EVENT, () => {
        void load();
      });
      if (result && typeof result.catch === "function") {
        void result.catch(() => {
          /* ignore listener setup failures in non-Tauri or test contexts */
        });
      }
    } catch {
      /* ignore listener setup failures in non-Tauri or test contexts */
    }
  }

  return {
    subscribe: state.subscribe,
    load,
    save: (disabled) => serial(() => saveNow(() => disabled)),
    setFeature: (id, on) =>
      serial(() => saveNow((current) => withFeatureState(current, id, on))),
  };

  async function saveNow(pick: (current: readonly string[]) => readonly string[]): Promise<boolean> {
      const current = get(state);
      if (!current.loaded) {
        // The state is only the cached copy, which lacks the ids this build
        // does not know: saving it would overwrite Rust's list with less.
        state.update((s) => ({
          ...s,
          error: "Feature settings have not been read yet. Try again once they load.",
        }));
        return false;
      }
      if (current.unreadable) {
        state.update((s) => ({
          ...s,
          error: s.error ?? "The features block in tools.json is unreadable. Fix or remove it first.",
        }));
        return false;
      }
      const next = [...reconcileDisabled(pick(current.disabled)), ...current.unknown];
      try {
        adopt(await invoke<FeaturesView>("cmd_features_save", { disabled: next }));
        return true;
      } catch (error) {
        state.update((s) => ({ ...s, error: message(error) }));
        return false;
      }
  }
}

export const featureStore: FeatureStore = createFeatureStore();

/** The disabled ids right now, for code that is not reactive. */
export function disabledFeatures(): readonly string[] {
  return get(featureStore).disabled;
}
