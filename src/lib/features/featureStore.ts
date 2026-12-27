// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, get, type Readable } from "svelte/store";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { browserStorage, type StorageLike } from "../repos/persist";
import { reconcileDisabled, unknownDisabled, withFeatureState } from "./clamp";

/** Last-known copy for the first synchronous render; Rust stays the owner. */
export const FEATURES_CACHE_KEY = "waylode_features_cache_v1";

/** What `cmd_features` and `cmd_features_save` answer (camelCase on the wire). */
export interface FeaturesView {
  disabled: string[];
  /** Those in `disabled` that only an organization policy turned off. */
  managed: string[];
  unreadable: boolean;
  error: string | null;
  knownBackground: string[];
}

export interface FeatureState {
  /** Known, non-pinned ids that are off. The only list the doors read. */
  disabled: readonly string[];
  /** Off only because an organization policy says so: not the person's choice. */
  managed: readonly string[];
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
  /** Seeds the store from a pre-fetched Rust `FeaturesView` (e.g. `cmd_boot_snapshot`). */
  hydrate(view: FeaturesView): void;
  /** Records a non-fatal load error without clearing the cached disabled list. */
  recordError(error: string): void;
  /** Writes the user's disabled set; resolves false when it was refused. */
  save(disabled: readonly string[]): Promise<boolean>;
  /**
   * Replaces what the person turned off, and leaves alone what an organization
   * policy did, as it stands when the write runs: a policy lifted a moment ago
   * must not leave its ids behind as the person's own choice.
   */
  saveOwn(disabled: readonly string[]): Promise<boolean>;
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
    managed: [],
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
      managed: reconcileDisabled(view.managed),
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

  return {
    subscribe: state.subscribe,
    load: () =>
      serial(async () => {
        try {
          adopt(await invoke<FeaturesView>("cmd_features"));
        } catch (error) {
          state.update((current) => ({ ...current, error: message(error) }));
        }
      }),
    hydrate: (view) => {
      adopt(view);
    },
    recordError: (error) => {
      state.update((current) => ({ ...current, error }));
    },
    // A preset or a profile asks for exactly this set, so there is no `base`.
    save: (disabled) => serial(() => saveNow(() => disabled, false)),
    saveOwn: (disabled) => serial(() => saveNow(() => [...disabled, ...get(state).managed])),
    setFeature: (id, on) =>
      serial(() => saveNow((current) => withFeatureState(current, id, on))),
  };

  async function saveNow(
    pick: (current: readonly string[]) => readonly string[],
    onlyTheDifference = true,
  ): Promise<boolean> {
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
      // With what it was changed from, so that Rust saves only the difference:
      // this copy may hold ids an organization policy turned off.
      const base = onlyTheDifference ? [...current.disabled, ...current.unknown] : null;
      try {
        adopt(await invoke<FeaturesView>("cmd_features_save", { disabled: next, base }));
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
