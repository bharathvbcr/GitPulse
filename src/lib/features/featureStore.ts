import { writable, get, type Readable } from "svelte/store";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { browserStorage, type StorageLike } from "../repos/persist";
import { reconcileDisabled, unknownDisabled } from "./clamp";

/** Last-known copy for the first synchronous render; Rust stays the owner. */
export const FEATURES_CACHE_KEY = "waylode_features_cache_v1";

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

  return {
    subscribe: state.subscribe,
    async load() {
      try {
        adopt(await invoke<FeaturesView>("cmd_features"));
      } catch (error) {
        state.update((current) => ({ ...current, error: message(error) }));
      }
    },
    async save(disabled) {
      const current = get(state);
      if (current.unreadable) {
        state.update((s) => ({
          ...s,
          error: s.error ?? "The features block in tools.json is unreadable. Fix or remove it first.",
        }));
        return false;
      }
      const next = [...reconcileDisabled(disabled), ...current.unknown];
      try {
        adopt(await invoke<FeaturesView>("cmd_features_save", { disabled: next }));
        return true;
      } catch (error) {
        state.update((s) => ({ ...s, error: message(error) }));
        return false;
      }
    },
  };
}

export const featureStore: FeatureStore = createFeatureStore();

/** The disabled ids right now, for code that is not reactive. */
export function disabledFeatures(): readonly string[] {
  return get(featureStore).disabled;
}
