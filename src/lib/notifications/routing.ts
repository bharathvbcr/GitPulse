/**
 * Unified notification routing policy across MaviBridge, ToastContainer, and
 * SessionAlertSettings.
 *
 * Enforces:
 * - Severity tiers:
 *     - "blocking": Blocking Permission / Conflict (needs_you, needs_input, conflicts)
 *     - "error": Error (failed turns, command errors)
 *     - "complete": Turn Complete (finished turn / informational updates)
 * - Quiet hours (`quiet_start` / `quiet_end` in minutes from midnight, supporting
 *   midnight wrap like 22:00 → 07:00)
 * - Per-repository and per-lane mutes
 * - Quick Focus / DND toggle (persisted locally)
 */

import { writable } from "svelte/store";
import type { ToastKind } from "../stores/toastStore";
import { settingsStore } from "../stores/settingsStore";

export type NotificationSeverity = "blocking" | "error" | "complete";

export const SEVERITY_LABELS: Record<NotificationSeverity, string> = {
  blocking: "Blocking Permission/Conflict",
  error: "Error",
  complete: "Turn Complete",
};

export interface NotificationRoutingPrefs {
  focusDnd: boolean;
  allowBlockingInFocus: boolean;
  mutedRepos: string[];
  mutedLanes: string[];
}

export interface RouteDecisionInput {
  severity: NotificationSeverity;
  repoPath?: string | null;
  laneId?: string | null;
  enabled?: boolean;
  quietStart?: number | null;
  quietEnd?: number | null;
  now?: Date;
  prefs: NotificationRoutingPrefs;
  /** Mutes synced from profile NotificationSettings (`muted_repository_ids`). */
  profileMutedRepos?: readonly string[];
}

export interface RouteDecision {
  deliver: boolean;
  reason: "ok" | "disabled" | "focus_dnd" | "quiet_hours" | "muted_repo" | "muted_lane";
}

const STORAGE_KEY = "waylode.notifications.routing.v1";

const DEFAULT_PREFS: NotificationRoutingPrefs = {
  focusDnd: false,
  allowBlockingInFocus: false,
  mutedRepos: [],
  mutedLanes: [],
};

function normalizeId(value: string | null | undefined): string {
  return (value ?? "").trim().replace(/\/+$/, "");
}

function readPrefs(): NotificationRoutingPrefs {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_PREFS };
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { ...DEFAULT_PREFS };
    }
    const obj = parsed as Record<string, unknown>;
    return {
      focusDnd: obj.focusDnd === true,
      allowBlockingInFocus: obj.allowBlockingInFocus === true,
      mutedRepos: Array.isArray(obj.mutedRepos)
        ? obj.mutedRepos.filter((v): v is string => typeof v === "string" && v.trim().length > 0).map(normalizeId)
        : [],
      mutedLanes: Array.isArray(obj.mutedLanes)
        ? obj.mutedLanes.filter((v): v is string => typeof v === "string" && v.trim().length > 0).map((v) => v.trim())
        : [],
    };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

function writePrefs(prefs: NotificationRoutingPrefs, syncBackend = true): void {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    /* ignore storage failures */
  }
  if (syncBackend) {
    void settingsStore.patch({ notificationsRouting: prefs as unknown as Record<string, unknown> });
  }
}

/**
 * Checks if `now` falls within `[quietStart, quietEnd)` in local minutes since midnight.
 * Handles overnight ranges (e.g. `quietStart = 1320` [22:00], `quietEnd = 420` [07:00]).
 */
export function isWithinQuietHours(
  quietStart: number | null | undefined,
  quietEnd: number | null | undefined,
  now: Date = new Date(),
): boolean {
  if (quietStart === null || quietStart === undefined || quietEnd === null || quietEnd === undefined) {
    return false;
  }
  if (!Number.isFinite(quietStart) || !Number.isFinite(quietEnd) || quietStart === quietEnd) {
    return false;
  }
  const minutes = now.getHours() * 60 + now.getMinutes();
  if (quietStart < quietEnd) {
    return minutes >= quietStart && minutes < quietEnd;
  }
  return minutes >= quietStart || minutes < quietEnd;
}

export function routeNotification(input: RouteDecisionInput): RouteDecision {
  if (input.enabled === false) {
    return { deliver: false, reason: "disabled" };
  }
  const repo = normalizeId(input.repoPath);
  if (repo) {
    const repoMuted =
      input.prefs.mutedRepos.some((r) => normalizeId(r) === repo) ||
      (input.profileMutedRepos?.some((r) => normalizeId(r) === repo) ?? false);
    if (repoMuted) return { deliver: false, reason: "muted_repo" };
  }
  const lane = (input.laneId ?? "").trim();
  if (lane && input.prefs.mutedLanes.includes(lane)) {
    return { deliver: false, reason: "muted_lane" };
  }
  if (input.prefs.focusDnd) {
    if (input.severity !== "blocking" || !input.prefs.allowBlockingInFocus) {
      return { deliver: false, reason: "focus_dnd" };
    }
  }
  if (isWithinQuietHours(input.quietStart, input.quietEnd, input.now)) {
    if (input.severity !== "blocking" || !input.prefs.allowBlockingInFocus) {
      return { deliver: false, reason: "quiet_hours" };
    }
  }
  return { deliver: true, reason: "ok" };
}

export function severityFromToastKind(kind: ToastKind): NotificationSeverity {
  if (kind === "error") return "error";
  if (kind === "warning") return "blocking";
  return "complete";
}

function createNotificationRoutingStore() {
  let current = readPrefs();
  const { subscribe, set } = writable<NotificationRoutingPrefs>(current);

  function updatePrefs(updater: (prev: NotificationRoutingPrefs) => NotificationRoutingPrefs) {
    current = updater(current);
    writePrefs(current);
    set(current);
  }

  return {
    subscribe,
    toggleFocusDnd(): boolean {
      let nextVal = false;
      updatePrefs((prev) => {
        nextVal = !prev.focusDnd;
        return { ...prev, focusDnd: nextVal };
      });
      return nextVal;
    },
    setFocusDnd(value: boolean): void {
      updatePrefs((prev) => ({ ...prev, focusDnd: value }));
    },
    setAllowBlockingInFocus(value: boolean): void {
      updatePrefs((prev) => ({ ...prev, allowBlockingInFocus: value }));
    },
    toggleMuteRepo(repoPath: string): void {
      const normalized = normalizeId(repoPath);
      if (!normalized) return;
      updatePrefs((prev) => {
        const exists = prev.mutedRepos.includes(normalized);
        return {
          ...prev,
          mutedRepos: exists
            ? prev.mutedRepos.filter((r) => r !== normalized)
            : [...prev.mutedRepos, normalized],
        };
      });
    },
    toggleMuteLane(laneId: string): void {
      const trimmed = laneId.trim();
      if (!trimmed) return;
      updatePrefs((prev) => {
        const exists = prev.mutedLanes.includes(trimmed);
        return {
          ...prev,
          mutedLanes: exists
            ? prev.mutedLanes.filter((l) => l !== trimmed)
            : [...prev.mutedLanes, trimmed],
        };
      });
    },
    clearMutes(): void {
      updatePrefs((prev) => ({ ...prev, mutedRepos: [], mutedLanes: [] }));
    },
    reloadForTest(): void {
      current = readPrefs();
      set(current);
    },
    hydrateFromSettings(raw: Record<string, unknown>): void {
      const next: NotificationRoutingPrefs = {
        focusDnd: raw.focusDnd === true,
        allowBlockingInFocus: raw.allowBlockingInFocus === true,
        mutedRepos: Array.isArray(raw.mutedRepos)
          ? raw.mutedRepos.filter((v): v is string => typeof v === "string" && v.trim().length > 0).map(normalizeId)
          : [],
        mutedLanes: Array.isArray(raw.mutedLanes)
          ? raw.mutedLanes.filter((v): v is string => typeof v === "string" && v.trim().length > 0).map((v) => v.trim())
          : [],
      };
      current = next;
      writePrefs(current, false);
      set(current);
    },
  };
}

export const notificationRoutingStore = createNotificationRoutingStore();

settingsStore.registerHydrator((settings) => {
  const routing = settings.notificationsRouting;
  if (routing && typeof routing === "object" && !Array.isArray(routing)) {
    notificationRoutingStore.hydrateFromSettings(routing as Record<string, unknown>);
  }
});
