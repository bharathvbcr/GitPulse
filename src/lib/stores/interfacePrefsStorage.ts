import { createDeferredWrite, flushOnPageHide } from "../async/deferredWrite";

export const STORAGE_KEY = "gitpulse_interface_prefs";

/** Current persisted schema version for `gitpulse_interface_prefs`. */
export const INTERFACE_PREFS_SCHEMA_VERSION = 1;

/**
 * How long a changed preference may wait before it is saved. A dock drag or a
 * settings slider changes a preference on every pointer move; each save
 * serializes every preference and writes it synchronously. Moves inside one
 * window share one save, and the page-hide flush covers the window the app
 * is closed in.
 */
export const INTERFACE_PERSIST_DELAY_MS = 250;

/** Retired or migrated keys that must never be resurrected in storage. */
export const RETIRED_PREF_KEYS: ReadonlySet<string> = new Set<string>([
  "showWalkthroughButton",
  "showHeaderActionLabels",
  "fleetOpen",
]);

export const UNSAFE_OBJECT_KEYS: ReadonlySet<string> = new Set<string>([
  "__proto__",
  "constructor",
  "prototype",
]);

const MAX_PRESERVED_UNKNOWN_KEYS = 64;

/**
 * All known top-level keys owned by any domain slice of `gitpulse_interface_prefs`.
 * Kept as a flat string set (zero domain imports) so the persistence layer can
 * distinguish unloaded slice keys from unknown future-version keys and can reset
 * or preserve user libraries (`savedThemes`, `taskBoards`, `savedProfiles`)
 * without loading lazy domain modules.
 */
const SLICE_KEYS: ReadonlySet<string> = new Set<string>([
  // Task board slice
  "taskLayout",
  "taskDensity",
  "taskHiddenColumns",
  "taskHiddenRepositories",
  "taskCardFields",
  "taskSwimlane",
  "taskOrder",
  "taskBoards",
  "taskShowArchivedWorkspaces",
  "taskNavigatorCollapsed",
  "taskRepositorySort",
  "taskQuickAddAssist",
  "taskHandoff",
  // Agent plane slice
  "agentsHiddenColumns",
  "agentsCompact",
  "agentsFilter",
  "agentsGroupByRepo",
  // Appearance themes shelf slice
  "savedThemes",
]);

const PRESERVED_USER_LIBRARY_KEYS: ReadonlySet<string> = new Set<string>([
  "savedThemes",
  "taskBoards",
  "savedProfiles",
]);

export type PrefsLifecycleEvent =
  | { type: "storage"; raw: Record<string, unknown> }
  | { type: "reset" }
  | { type: "restoreUserDefaults"; raw: Record<string, unknown> };

type Listener = (event: PrefsLifecycleEvent) => void;

let knownCoreKeys: ReadonlySet<string> = new Set();
let rawRecord: Record<string, unknown> = {};
let preservedSchemaVersion: number = INTERFACE_PREFS_SCHEMA_VERSION;
let hydrated = false;
const listeners = new Set<Listener>();

function readRawFromLocalStorage(): {
  record: Record<string, unknown>;
  schemaVersion: number;
  hasStored: boolean;
} {
  if (typeof window === "undefined" || !window.localStorage) {
    return { record: {}, schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION, hasStored: false };
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return { record: {}, schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION, hasStored: false };
    }
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { record: {}, schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION, hasStored: false };
    }
    const obj = parsed as Record<string, unknown>;
    const schemaVersion =
      typeof obj.schemaVersion === "number" &&
      Number.isInteger(obj.schemaVersion) &&
      obj.schemaVersion >= INTERFACE_PREFS_SCHEMA_VERSION
        ? obj.schemaVersion
        : INTERFACE_PREFS_SCHEMA_VERSION;

    const record: Record<string, unknown> = {};
    let keptUnknown = 0;
    for (const [key, value] of Object.entries(obj)) {
      if (UNSAFE_OBJECT_KEYS.has(key) || value === undefined) continue;
      if (RETIRED_PREF_KEYS.has(key)) {
        // Keep `fleetOpen` and `showHeaderActionLabels` only in the initial read snapshot
        // so one-time legacy readers can migrate them, never persisted back.
        if (key === "fleetOpen" || key === "showHeaderActionLabels") {
          record[key] = value;
        }
        continue;
      }
      const isKnown = knownCoreKeys.has(key) || SLICE_KEYS.has(key);
      if (!isKnown) {
        if (keptUnknown >= MAX_PRESERVED_UNKNOWN_KEYS) continue;
        keptUnknown += 1;
      }
      record[key] = value;
    }
    return { record, schemaVersion, hasStored: true };
  } catch {
    return { record: {}, schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION, hasStored: false };
  }
}

function ensureHydrated(): void {
  if (hydrated) return;
  hydrated = true;
  const loaded = readRawFromLocalStorage();
  rawRecord = loaded.record;
  preservedSchemaVersion = loaded.schemaVersion;
}

function writeRawToLocalStorage(): void {
  if (typeof window === "undefined" || !window.localStorage) return;
  try {
    const payload: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(rawRecord)) {
      if (
        RETIRED_PREF_KEYS.has(key) ||
        UNSAFE_OBJECT_KEYS.has(key) ||
        value === undefined
      ) {
        continue;
      }
      payload[key] = value;
    }
    payload.schemaVersion = Math.max(INTERFACE_PREFS_SCHEMA_VERSION, preservedSchemaVersion);
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    /* ignore quota / private-mode failures */
  }
}

const pendingSave = createDeferredWrite(() => writeRawToLocalStorage(), INTERFACE_PERSIST_DELAY_MS);
flushOnPageHide(() => pendingSave.flush());

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key !== STORAGE_KEY || !event.newValue) return;
    const loaded = readRawFromLocalStorage();
    rawRecord = loaded.record;
    preservedSchemaVersion = loaded.schemaVersion;
    hydrated = true;
    for (const listener of listeners) {
      listener({ type: "storage", raw: rawRecord });
    }
  });
}

/**
 * Registers the boot core's key set so unknown-key bounding distinguishes core
 * keys from future-version keys. Must be called before the first read.
 */
export function registerCorePrefKeys(keys: Iterable<string>): void {
  knownCoreKeys = new Set(keys);
}

/**
 * Returns the raw persisted record for `gitpulse_interface_prefs`, hydrating
 * synchronously from `localStorage` on first access.
 */
export function readRawPrefs(): { raw: Record<string, unknown>; hasStored: boolean } {
  if (!hydrated) {
    hydrated = true;
    const loaded = readRawFromLocalStorage();
    rawRecord = loaded.record;
    preservedSchemaVersion = loaded.schemaVersion;
    return { raw: rawRecord, hasStored: loaded.hasStored };
  }
  return { raw: rawRecord, hasStored: Object.keys(rawRecord).length > 0 };
}

/**
 * Seeds a slice's sanitized initial values into the in-memory snapshot without
 * scheduling a write.
 */
export function seedSlicePrefs(values: Record<string, unknown>): void {
  ensureHydrated();
  for (const [key, value] of Object.entries(values)) {
    if (!UNSAFE_OBJECT_KEYS.has(key) && !RETIRED_PREF_KEYS.has(key)) {
      rawRecord[key] = value;
    }
  }
}

/**
 * Merges a partial update into the shared snapshot and schedules a single
 * deferred write to `gitpulse_interface_prefs`. Sibling slice keys are preserved.
 */
export function patchRawPrefs(partial: Record<string, unknown>): void {
  ensureHydrated();
  for (const [key, value] of Object.entries(partial)) {
    if (!UNSAFE_OBJECT_KEYS.has(key) && !RETIRED_PREF_KEYS.has(key)) {
      rawRecord[key] = value;
    }
  }
  pendingSave.schedule();
}

/**
 * Merges a partial update and flushes immediately to `localStorage`.
 */
export function commitRawPrefs(partial: Record<string, unknown>): void {
  ensureHydrated();
  pendingSave.cancel();
  for (const [key, value] of Object.entries(partial)) {
    if (!UNSAFE_OBJECT_KEYS.has(key) && !RETIRED_PREF_KEYS.has(key)) {
      rawRecord[key] = value;
    }
  }
  writeRawToLocalStorage();
}

/** Flushes any pending deferred write across all slices immediately. */
export function flushRawPrefs(): void {
  pendingSave.flush();
}

/**
 * Resets all stored preferences to defaults and notifies all mounted slices.
 * When `preserveUserLibraries` is true (Settings "Restore defaults"), keeps
 * `savedThemes`, `taskBoards`, and `savedProfiles` intact even if their owning
 * slices have not been mounted yet.
 */
export function resetAllPrefs(
  coreDefaults: Record<string, unknown>,
  options: { preserveUserLibraries?: boolean } = {},
): void {
  ensureHydrated();
  pendingSave.cancel();
  const nextRaw: Record<string, unknown> = { ...coreDefaults };
  if (options.preserveUserLibraries) {
    for (const key of PRESERVED_USER_LIBRARY_KEYS) {
      if (key in rawRecord) {
        nextRaw[key] = rawRecord[key];
      }
    }
  } else {
    preservedSchemaVersion = INTERFACE_PREFS_SCHEMA_VERSION;
  }
  rawRecord = nextRaw;
  const event: PrefsLifecycleEvent = options.preserveUserLibraries
    ? { type: "restoreUserDefaults", raw: rawRecord }
    : { type: "reset" };
  for (const listener of listeners) {
    listener(event);
  }
  writeRawToLocalStorage();
}

/** Subscribes a slice to cross-tab storage refreshes and global resets. */
export function subscribePrefsLifecycle(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Helper shared by slices: boolean with safe fallback. */
export function prefBool(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

const MAX_STORED_COLUMNS = 32;

/** Column keys from storage: strings only, deduped, bounded. */
export function prefColumnKeys(value: unknown, fallback: string[]): string[] {
  if (!Array.isArray(value)) return [...fallback];
  const seen = new Set<string>();
  for (const entry of value) {
    if (typeof entry !== "string" || entry === "") continue;
    seen.add(entry);
    if (seen.size >= MAX_STORED_COLUMNS) break;
  }
  return [...seen];
}
