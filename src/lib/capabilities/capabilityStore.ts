import { writable, get, type Readable } from "svelte/store";
import { invoke as defaultInvoke } from "../ipc/invoke";
import { browserStorage, type StorageLike, type ViewTab } from "../repos/persist";
import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
import { orderedViewNav, VIEW_NAV, type ViewNavItem } from "../views/viewNav";
import { sectionsFor, type ViewSection } from "../views/viewRegistry";
import { sectionFeatureId, viewFeatureId } from "../features/catalog";
import {
  clampCapabilityState,
  isCapabilityPinned,
  type CapabilityState,
} from "./registry";
import {
  capabilitiesFromInterfacePrefs,
  capabilitiesFromLegacyDisabled,
  legacyDisabledFromCapabilities,
  mergeCapabilityMaps,
  splitKnownAndUnknownCapabilities,
} from "./migration";

/** Last-known copy for synchronous first paint; Rust (`tools.json`) stays the owner. */
export const CAPABILITIES_CACHE_KEY = "waylode_capabilities_cache_v1";
const LEGACY_FEATURES_CACHE_KEY = "waylode_features_cache_v1";
const LEGACY_MIGRATED_KEY = "waylode_capabilities_migrated_v1";

export const CAPABILITY_DISABLED_REASON = "Disabled in Settings → Workspace";
export const CAPABILITY_HIDDEN_REASON = "Hidden in Settings → Workspace";

/** What `cmd_capabilities` and `cmd_capabilities_save` answer (camelCase on the wire). */
export interface CapabilitiesView {
  states: Record<string, CapabilityState>;
  disabled: string[];
  unreadable: boolean;
  error: string | null;
  knownBackground: string[];
}

export interface CapabilityStoreState {
  /** Known, clamped non-enabled states (`hidden` | `disabled`). Absent means `enabled`. */
  states: Readonly<Record<string, CapabilityState>>;
  /** Unknown ids from newer builds, preserved verbatim on save. */
  unknown: Readonly<Record<string, CapabilityState>>;
  /** Legacy disabled list derived from `states` (for backwards-compatible consumers). */
  disabled: readonly string[];
  /** True when tools.json capabilities/features block was unreadable (fail-open). */
  unreadable: boolean;
  /** Last load/save error or unreadable fault message. */
  error: string | null;
  /** True once Rust has answered this session. */
  loaded: boolean;
}

export interface CapabilityVisibilityContext {
  /** True when the view, section, or surface is currently open/active on screen. */
  active?: boolean;
  /** True when unresolved merge conflicts exist (pins Work / Work → Overview). */
  hasConflicts?: boolean;
}

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

export interface CapabilityStoreDeps {
  invoke?: Invoke;
  storage?: StorageLike | null;
  readLegacyPrefs?: () => Partial<InterfacePrefs> | null;
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Pure selector: effective state of `id` under `storeState`. */
export function capabilityStateOf(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  id: string,
): CapabilityState {
  if (storeState.unreadable || isCapabilityPinned(id)) return "enabled";
  const raw = storeState.states[id];
  return raw ? clampCapabilityState(id, raw) : "enabled";
}

function parentViewIdForSection(id: string): string | null {
  if (!id.startsWith("section:")) return null;
  const rest = id.slice("section:".length);
  const sep = rest.indexOf(":");
  return sep > 0 ? viewFeatureId(rest.slice(0, sep)) : null;
}

/** Pure selector: whether `id` is enabled (not `disabled`, and parent view not `disabled`). */
export function isCapabilityEnabled(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  id: string,
): boolean {
  const parentView = parentViewIdForSection(id);
  if (parentView && capabilityStateOf(storeState, parentView) === "disabled") {
    return false;
  }
  return capabilityStateOf(storeState, id) !== "disabled";
}

/**
 * Pure selector: whether `id` should be shown in primary chrome (header, section bar,
 * status bar, title bar).
 *
 * - A `disabled` capability is never visible (even if active or conflicts exist).
 * - A `hidden` capability is omitted from primary chrome unless `context.active`
 *   is true or `context.hasConflicts` pins Work / Work → Overview.
 */
export function isCapabilityVisible(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  id: string,
  context?: CapabilityVisibilityContext,
): boolean {
  if (!isCapabilityEnabled(storeState, id)) return false;
  if (context?.active) return true;
  if (context?.hasConflicts && (id === "view:work" || id === "section:work:overview")) {
    return true;
  }
  return capabilityStateOf(storeState, id) === "enabled";
}

/** Pure selector: human-readable reason why `id` is hidden or disabled, or undefined if enabled. */
export function capabilityVisibilityReason(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  id: string,
): string | undefined {
  const parentView = parentViewIdForSection(id);
  if (parentView && capabilityStateOf(storeState, parentView) === "disabled") {
    return CAPABILITY_DISABLED_REASON;
  }
  const state = capabilityStateOf(storeState, id);
  if (state === "disabled") return CAPABILITY_DISABLED_REASON;
  if (state === "hidden") return CAPABILITY_HIDDEN_REASON;
  return undefined;
}

/** Header views filtered exclusively through `capabilityStore` state, in user/registry order. */
export function visibleViewNavForCapabilities(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  context: {
    activeTab: ViewTab;
    conflictedCount?: number;
    viewOrder?: readonly ViewTab[];
  },
  items: readonly ViewNavItem[] = VIEW_NAV,
): ViewNavItem[] {
  const ordered = orderedViewNav(context.viewOrder, items);
  const hasConflicts = (context.conflictedCount ?? 0) > 0;
  return ordered.filter((item) =>
    isCapabilityVisible(storeState, viewFeatureId(item.id), {
      active: item.id === context.activeTab,
      hasConflicts,
    }),
  );
}

/** Sections of `tab` filtered exclusively through `capabilityStore` state. */
export function visibleSectionsForCapabilities(
  storeState: Pick<CapabilityStoreState, "states" | "unreadable">,
  tab: ViewTab,
  context: {
    activeSection?: string | null;
    conflictedCount?: number;
  } = {},
): ViewSection[] {
  const hasConflicts = (context.conflictedCount ?? 0) > 0;
  return sectionsFor(tab).filter((section) =>
    isCapabilityVisible(storeState, sectionFeatureId(tab, section.id), {
      active: section.id === context.activeSection,
      hasConflicts,
    }),
  );
}

function readCache(
  storage: StorageLike | null,
  readLegacyPrefs?: () => Partial<InterfacePrefs> | null,
): Record<string, CapabilityState> {
  if (storage) {
    try {
      const raw = storage.getItem(CAPABILITIES_CACHE_KEY);
      if (raw !== null) {
        return splitKnownAndUnknownCapabilities(JSON.parse(raw)).known;
      }
    } catch {
      // Fall through to legacy cache migration.
    }
  }

  let legacyDisabled: string[] = [];
  if (storage) {
    try {
      const rawFeatures = storage.getItem(LEGACY_FEATURES_CACHE_KEY);
      if (rawFeatures !== null) {
        const parsed = JSON.parse(rawFeatures);
        if (Array.isArray(parsed)) {
          legacyDisabled = parsed.filter((x): x is string => typeof x === "string");
        }
      }
    } catch {
      // Ignore corrupt legacy cache.
    }
  }
  const legacyPrefs = readLegacyPrefs ? readLegacyPrefs() : null;
  return splitKnownAndUnknownCapabilities(
    mergeCapabilityMaps(
      legacyPrefs ? capabilitiesFromInterfacePrefs(legacyPrefs) : null,
      capabilitiesFromLegacyDisabled(legacyDisabled),
    ),
  ).known;
}

function statesEqual(
  a: Readonly<Record<string, CapabilityState>>,
  b: Readonly<Record<string, CapabilityState>>,
): boolean {
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  return keysA.every((k) => a[k] === b[k]);
}

export interface CapabilityStore extends Readable<CapabilityStoreState> {
  /** Reads Rust's capabilities view, migrates legacy interfaceStore hidden lists once, and updates cache. */
  load(): Promise<void>;
  /** Replaces the known capability states map; preserves unknown ids. */
  save(states: Readonly<Record<string, CapabilityState>>): Promise<boolean>;
  /** Sets one capability's state against the latest state in serialized order. */
  setState(id: string, nextState: CapabilityState): Promise<boolean>;
  /** Resets all known capabilities to `enabled` (preserving unknown ids). */
  resetAll(): Promise<boolean>;
  /** Pure selector reading current store snapshot. */
  isVisible(id: string, context?: CapabilityVisibilityContext): boolean;
  /** Pure selector reading current store snapshot. */
  isEnabled(id: string): boolean;
  /** Pure selector reading current store snapshot. */
  visibilityReason(id: string): string | undefined;
  /** Pure selector reading current store snapshot. */
  stateOf(id: string): CapabilityState;
  /** Adopts a legacy `disabled` list (e.g. from workspace presets / featureStore). */
  saveLegacyDisabled(disabled: readonly string[]): Promise<boolean>;
}

let singletonSetter: ((next: CapabilityStoreState) => void) | null = null;

export function createCapabilityStore(
  deps: CapabilityStoreDeps = {},
  onStateSetter?: (setter: (next: CapabilityStoreState) => void) => void,
): CapabilityStore {
  const invoke: Invoke = deps.invoke ?? defaultInvoke;
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;
  const readLegacyPrefs = deps.readLegacyPrefs ?? (() => get(interfaceStore));

  const initialStates = readCache(storage, readLegacyPrefs);
  const state = writable<CapabilityStoreState>({
    states: initialStates,
    unknown: {},
    disabled: legacyDisabledFromCapabilities(initialStates),
    unreadable: false,
    error: null,
    loaded: false,
  });
  onStateSetter?.(state.set);

  function adopt(view: CapabilitiesView) {
    const mergedFromView = mergeCapabilityMaps(
      view.states,
      capabilitiesFromLegacyDisabled(view.disabled ?? []),
    );
    const { known, unknown } = splitKnownAndUnknownCapabilities(mergedFromView);
    const disabled = legacyDisabledFromCapabilities(known);
    state.set({
      states: known,
      unknown,
      disabled,
      unreadable: view.unreadable === true,
      error: typeof view.error === "string" ? view.error : null,
      loaded: true,
    });
    try {
      storage?.setItem(CAPABILITIES_CACHE_KEY, JSON.stringify(known));
      storage?.setItem(LEGACY_FEATURES_CACHE_KEY, JSON.stringify(disabled));
    } catch {
      // Cache only accelerates first paint; Rust owns the persisted file.
    }
  }

  let queue: Promise<unknown> = Promise.resolve();
  function serial<T>(run: () => Promise<T>): Promise<T> {
    const next = queue.then(run, run);
    queue = next.catch(() => undefined);
    return next;
  }

  async function saveNow(
    pick: (current: Readonly<Record<string, CapabilityState>>) => Readonly<Record<string, CapabilityState>>,
  ): Promise<boolean> {
    const current = get(state);
    if (!current.loaded) {
      state.update((s) => ({
        ...s,
        error: "Capability settings have not been read yet. Try again once they load.",
      }));
      return false;
    }
    if (current.unreadable) {
      state.update((s) => ({
        ...s,
        error:
          s.error ??
          "The capabilities block in tools.json is unreadable. Fix or remove it first.",
      }));
      return false;
    }
    const { known } = splitKnownAndUnknownCapabilities(pick(current.states));
    const nextPayload: Record<string, CapabilityState> = { ...known, ...current.unknown };
    try {
      adopt(await invoke<CapabilitiesView>("cmd_capabilities_save", { states: nextPayload }));
      return true;
    } catch (error) {
      state.update((s) => ({ ...s, error: message(error) }));
      return false;
    }
  }

  return {
    subscribe: state.subscribe,
    load: () =>
      serial(async () => {
        try {
          const view = await invoke<CapabilitiesView>("cmd_capabilities");
          adopt(view);

          // One-time deterministic migration of legacy interfaceStore visibility prefs
          // into tools.json v2 capabilities (disabled > hidden > enabled).
          const alreadyMigrated = storage?.getItem(LEGACY_MIGRATED_KEY) === "1";
          if (!alreadyMigrated && !view.unreadable) {
            const legacyPrefs = readLegacyPrefs();
            const fromPrefs = legacyPrefs ? capabilitiesFromInterfacePrefs(legacyPrefs) : {};
            if (Object.keys(fromPrefs).length > 0) {
              const current = get(state);
              const merged = mergeCapabilityMaps(fromPrefs, current.states);
              if (!statesEqual(merged, current.states)) {
                const payload: Record<string, CapabilityState> = {
                  ...merged,
                  ...current.unknown,
                };
                try {
                  adopt(
                    await invoke<CapabilitiesView>("cmd_capabilities_save", {
                      states: payload,
                    }),
                  );
                } catch {
                  // Keep local merged view even if save fails; retry next load.
                  return;
                }
              }
            }
            try {
              storage?.setItem(LEGACY_MIGRATED_KEY, "1");
            } catch {
              // Ignore storage quota errors.
            }
          }
        } catch (error) {
          state.update((current) => ({ ...current, error: message(error) }));
        }
      }),
    save: (nextStates) => serial(() => saveNow(() => nextStates)),
    setState: (id, nextState) =>
      serial(() =>
        saveNow((current) => {
          const clamped = clampCapabilityState(id, nextState);
          const next = { ...current };
          if (clamped === "enabled") {
            delete next[id];
          } else {
            next[id] = clamped;
          }
          return next;
        }),
      ),
    resetAll: () => serial(() => saveNow(() => ({}))),
    isVisible: (id, context) => isCapabilityVisible(get(state), id, context),
    isEnabled: (id) => isCapabilityEnabled(get(state), id),
    visibilityReason: (id) => capabilityVisibilityReason(get(state), id),
    stateOf: (id) => capabilityStateOf(get(state), id),
    saveLegacyDisabled: (disabled) =>
      serial(() =>
        saveNow((current) => {
          // Preserve hidden states for capabilities not in the disabled list,
          // and apply the new disabled list with disabled > hidden precedence.
          const hiddenOnly: Record<string, CapabilityState> = {};
          for (const [id, st] of Object.entries(current)) {
            if (st === "hidden" && !id.startsWith("hide:")) {
              hiddenOnly[id] = "hidden";
            }
          }
          return mergeCapabilityMaps(hiddenOnly, capabilitiesFromLegacyDisabled(disabled));
        }),
      ),
  };
}

export const capabilityStore: CapabilityStore = createCapabilityStore({}, (setter) => {
  singletonSetter = setter;
});

/**
 * Test-only helper to synchronously seed the singleton `capabilityStore` state
 * for SSR component tests without requiring Tauri IPC.
 */
export function setCapabilitiesForTests(
  states: Readonly<Record<string, CapabilityState>> = {},
): void {
  const { known, unknown } = splitKnownAndUnknownCapabilities(states);
  const disabled = legacyDisabledFromCapabilities(known);
  singletonSetter?.({
    states: known,
    unknown,
    disabled,
    unreadable: false,
    error: null,
    loaded: true,
  });
}
