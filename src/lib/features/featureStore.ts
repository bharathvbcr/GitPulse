import { writable, get, type Readable } from "svelte/store";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { browserStorage, type StorageLike } from "../repos/persist";
import { isOptInFeature } from "./catalog";
import {
  reconcileDisabled,
  reconcileEnabled,
  unknownDisabled,
  unknownEnabled,
  withEnabledState,
  withFeatureState,
} from "./clamp";

/** Last-known copy for the first synchronous render; Rust stays the owner. */
export const FEATURES_CACHE_KEY = "waylode_features_cache_v1";

/** Legacy localStorage key where background automation toggles lived before Spec 005 T-18. */
export const LEGACY_INTERFACE_PREFS_KEY = "gitpulse_interface_prefs";

const LEGACY_BACKGROUND_PREF_KEYS = [
  "autoScanGithubAlerts",
  "autoRunCoverage",
  "checkForUpdates",
] as const;

/** What `cmd_features` and `cmd_features_save` answer (camelCase on the wire). */
export interface FeaturesView {
  disabled: string[];
  enabled?: string[];
  unreadable: boolean;
  error: string | null;
  knownBackground: string[];
  knownOptInBackground?: string[];
}

export interface FeatureState {
  /** Known, non-pinned default-on ids that are off. */
  disabled: readonly string[];
  /** Known opt-in ids that the user explicitly turned on. Empty until `loaded` and when `unreadable`. */
  enabled: readonly string[];
  /** Ids in `disabled` this build does not know; kept so a save does not drop them. */
  unknown: readonly string[];
  /** Ids in `enabled` this build does not know; kept so a save does not drop them. */
  unknownEnabled: readonly string[];
  /** The `features` block could not be read: default-on features stay on, opt-in stay off, saves are refused. */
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

interface LegacyBackgroundPrefs {
  readonly raw: Record<string, unknown>;
  readonly disableGithubAlerts: boolean;
  readonly enableAutoCoverage: boolean;
  readonly enableUpdateCheck: boolean;
}

function readLegacyBackgroundPrefs(storage: StorageLike | null): LegacyBackgroundPrefs | null {
  if (!storage) return null;
  try {
    const rawText = storage.getItem(LEGACY_INTERFACE_PREFS_KEY);
    if (!rawText) return null;
    const parsed: unknown = JSON.parse(rawText);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const obj = parsed as Record<string, unknown>;
    const hasAny = LEGACY_BACKGROUND_PREF_KEYS.some((key) =>
      Object.prototype.hasOwnProperty.call(obj, key),
    );
    if (!hasAny) return null;
    return {
      raw: obj,
      // Strict equality so corrupt values never silently disable or opt in.
      disableGithubAlerts: obj.autoScanGithubAlerts === false,
      enableAutoCoverage: obj.autoRunCoverage === true,
      enableUpdateCheck: obj.checkForUpdates === true,
    };
  } catch {
    return null;
  }
}

function stripLegacyBackgroundPrefs(storage: StorageLike | null, raw: Record<string, unknown>) {
  if (!storage) return;
  try {
    const cleaned: Record<string, unknown> = { ...raw };
    for (const key of LEGACY_BACKGROUND_PREF_KEYS) {
      delete cleaned[key];
    }
    storage.setItem(LEGACY_INTERFACE_PREFS_KEY, JSON.stringify(cleaned));
  } catch {
    // Ignore storage quota/private-mode errors; interfaceStore's RETIRED_PREF_KEYS
    // will also strip them on the next preference save.
  }
}

export interface FeatureStore extends Readable<FeatureState> {
  /** Reads Rust's answer and replaces the state (and the cache) with it. */
  load(): Promise<void>;
  /** Writes the user's disabled set (and optionally enabled set); resolves false when refused. */
  save(disabled: readonly string[], enabled?: readonly string[]): Promise<boolean>;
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
    enabled: [],
    unknown: [],
    unknownEnabled: [],
    unreadable: false,
    error: null,
    loaded: false,
  });

  /** Applies a Rust answer; the cache is written only from here. */
  function adopt(view: FeaturesView) {
    const unreadable = view.unreadable === true;
    const disabled = unreadable ? [] : reconcileDisabled(view.disabled);
    const enabled = unreadable ? [] : reconcileEnabled(view.enabled);
    state.set({
      disabled,
      enabled,
      unknown: unreadable ? [] : unknownDisabled(view.disabled),
      unknownEnabled: unreadable ? [] : unknownEnabled(view.enabled),
      unreadable,
      error: typeof view.error === "string" ? view.error : null,
      loaded: true,
    });
    try {
      storage?.setItem(FEATURES_CACHE_KEY, JSON.stringify(disabled));
    } catch {
      // The copy only speeds the first paint; Rust is still the owner.
    }
  }

  let migrated = false;

  /**
   * One-time startup migration from legacy `gitpulse_interface_prefs` toggles
   * into Rust-owned `tools.json`. Runs only after a clean `cmd_features` load
   * when `!unreadable`, so an unreadable file is never overwritten.
   */
  async function migrateLegacyPrefsIfNeeded() {
    if (migrated) return;
    const current = get(state);
    if (!current.loaded || current.unreadable) return;
    const legacy = readLegacyBackgroundPrefs(storage);
    if (!legacy) {
      migrated = true;
      return;
    }

    const nextDisabled = [...current.disabled, ...current.unknown];
    const nextEnabled = [...current.enabled, ...current.unknownEnabled];
    let changed = false;

    if (legacy.disableGithubAlerts && !nextDisabled.includes("bg:github-alerts")) {
      nextDisabled.push("bg:github-alerts");
      changed = true;
    }
    if (legacy.enableAutoCoverage && !nextEnabled.includes("bg:auto-coverage")) {
      nextEnabled.push("bg:auto-coverage");
      changed = true;
    }
    if (legacy.enableUpdateCheck && !nextEnabled.includes("bg:update-check")) {
      nextEnabled.push("bg:update-check");
      changed = true;
    }

    if (changed) {
      try {
        adopt(
          await invoke<FeaturesView>("cmd_features_save", {
            disabled: nextDisabled,
            enabled: nextEnabled,
          }),
        );
      } catch (error) {
        state.update((s) => ({ ...s, error: message(error) }));
        return;
      }
    }

    stripLegacyBackgroundPrefs(storage, legacy.raw);
    migrated = true;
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
          await migrateLegacyPrefsIfNeeded();
        } catch (error) {
          state.update((current) => ({ ...current, error: message(error) }));
        }
      }),
    save: (disabled, enabled) =>
      serial(() =>
        saveNow((current) => ({
          disabled,
          enabled: enabled === undefined ? current.enabled : enabled,
          includeEnabled: enabled !== undefined,
        })),
      ),
    setFeature: (id, on) =>
      serial(() =>
        saveNow((current) =>
          isOptInFeature(id)
            ? {
                disabled: current.disabled,
                enabled: withEnabledState(current.enabled, id, on),
                includeEnabled: true,
              }
            : {
                disabled: withFeatureState(current.disabled, id, on),
                enabled: current.enabled,
                includeEnabled: false,
              },
        ),
      ),
  };

  async function saveNow(
    pick: (current: FeatureState) => {
      disabled: readonly string[];
      enabled: readonly string[];
      includeEnabled: boolean;
    },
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
    const picked = pick(current);
    const nextDisabled = [...reconcileDisabled(picked.disabled), ...current.unknown];
    const args: Record<string, unknown> = { disabled: nextDisabled };
    if (picked.includeEnabled) {
      args.enabled = [...reconcileEnabled(picked.enabled), ...current.unknownEnabled];
    }
    try {
      adopt(await invoke<FeaturesView>("cmd_features_save", args));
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
