import type { TrackerKind } from "./client";

export const TRACKER_SETTINGS_STORAGE_KEY = "waylode.forge.trackerSettings.v1";

export interface TrackerSettings {
  trackerKind: TrackerKind;
  linearTeamKey: string;
  jiraBaseUrl: string;
  jiraJql: string;
  jiraEmail: string;
  fetchLimit: number;
}

export const DEFAULT_TRACKER_SETTINGS: Readonly<TrackerSettings> = Object.freeze({
  trackerKind: "linear",
  linearTeamKey: "",
  jiraBaseUrl: "",
  jiraJql: "ORDER BY updated DESC",
  jiraEmail: "",
  fetchLimit: 20,
});

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function resolveStorage(storage?: StorageLike | null): StorageLike | null {
  if (storage !== undefined) return storage;
  try {
    return typeof globalThis !== "undefined" && globalThis.localStorage
      ? globalThis.localStorage
      : null;
  } catch {
    return null;
  }
}

export function clampTrackerFetchLimit(raw: unknown): number {
  const num = typeof raw === "number" ? raw : Number(raw);
  if (!Number.isFinite(num)) return DEFAULT_TRACKER_SETTINGS.fetchLimit;
  return Math.min(50, Math.max(1, Math.trunc(num)));
}

/**
 * Normalizes persisted tracker form fields. Only allowlisted non-secret fields
 * are retained; tokens/secrets are never read from or written to browser storage.
 */
export function normalizeTrackerSettings(raw: unknown): TrackerSettings {
  if (!raw || typeof raw !== "object") {
    return { ...DEFAULT_TRACKER_SETTINGS };
  }
  const obj = raw as Record<string, unknown>;
  const trackerKind: TrackerKind = obj.trackerKind === "jira" ? "jira" : "linear";
  const linearTeamKey = typeof obj.linearTeamKey === "string" ? obj.linearTeamKey : "";
  const jiraBaseUrl = typeof obj.jiraBaseUrl === "string" ? obj.jiraBaseUrl : "";
  const jiraJql =
    typeof obj.jiraJql === "string" ? obj.jiraJql : DEFAULT_TRACKER_SETTINGS.jiraJql;
  const jiraEmail = typeof obj.jiraEmail === "string" ? obj.jiraEmail : "";
  const fetchLimit = clampTrackerFetchLimit(obj.fetchLimit);

  return {
    trackerKind,
    linearTeamKey,
    jiraBaseUrl,
    jiraJql,
    jiraEmail,
    fetchLimit,
  };
}

/** Loads non-secret Linear/Jira form fields from local workspace storage safely. */
export function loadTrackerSettings(storage?: StorageLike | null): TrackerSettings {
  const store = resolveStorage(storage);
  if (!store) return { ...DEFAULT_TRACKER_SETTINGS };
  try {
    const raw = store.getItem(TRACKER_SETTINGS_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_TRACKER_SETTINGS };
    return normalizeTrackerSettings(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_TRACKER_SETTINGS };
  }
}

/** Persists non-secret Linear/Jira form fields to local workspace storage safely. */
export function saveTrackerSettings(
  settings: TrackerSettings,
  storage?: StorageLike | null,
): void {
  const store = resolveStorage(storage);
  if (!store) return;
  const clean = normalizeTrackerSettings(settings);
  try {
    store.setItem(TRACKER_SETTINGS_STORAGE_KEY, JSON.stringify(clean));
  } catch {
    // Ignore quota or unavailable storage errors.
  }
}
