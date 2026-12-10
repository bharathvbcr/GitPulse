import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import type {
  CooldownEnqueueRequest,
  CooldownEntry,
  CooldownEntryStatus,
  CooldownPolicy,
  CooldownQueueSnapshot,
  CooldownResumeDispatch,
} from "./types";

export const COOLDOWN_UPDATED_EVENT = "cooldown-queue-updated";
export const COOLDOWN_RESUME_EVENT = "cooldown-queue-resume";

export async function cooldownList(): Promise<CooldownQueueSnapshot> {
  return invoke<CooldownQueueSnapshot>("cmd_cooldown_list");
}

export async function cooldownEnqueue(request: CooldownEnqueueRequest): Promise<CooldownEntry> {
  return invoke<CooldownEntry>("cmd_cooldown_enqueue", { request });
}

export async function cooldownCancel(entryId: string): Promise<CooldownQueueSnapshot> {
  return invoke<CooldownQueueSnapshot>("cmd_cooldown_cancel", { entryId });
}

export async function cooldownResumeNow(
  entryId: string,
  useFallback = false,
): Promise<CooldownResumeDispatch> {
  return invoke<CooldownResumeDispatch>("cmd_cooldown_resume_now", {
    entryId,
    useFallback,
  });
}

export async function cooldownUpdatePolicy(policy: CooldownPolicy): Promise<CooldownQueueSnapshot> {
  return invoke<CooldownQueueSnapshot>("cmd_cooldown_update_policy", { policy });
}

export async function cooldownMarkOutcome(
  entryId: string,
  status: CooldownEntryStatus,
  error: string | null = null,
): Promise<CooldownQueueSnapshot> {
  return invoke<CooldownQueueSnapshot>("cmd_cooldown_mark_outcome", {
    entryId,
    status,
    error,
  });
}

export async function onCooldownUpdated(
  handler: (snapshot: CooldownQueueSnapshot) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<CooldownQueueSnapshot>(COOLDOWN_UPDATED_EVENT, (ev) => handler(ev.payload));
}

export async function onCooldownResume(
  handler: (dispatch: CooldownResumeDispatch) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<CooldownResumeDispatch>(COOLDOWN_RESUME_EVENT, (ev) => handler(ev.payload));
}

/** Formats remaining milliseconds as `MM:SS` (under 1h) or `Xh Ym` (1h+). */
export function formatCooldownRemaining(remainingMs: number): string {
  const totalSecs = Math.max(0, Math.ceil(remainingMs / 1000));
  if (totalSecs >= 3600) {
    const hours = Math.floor(totalSecs / 3600);
    const mins = Math.floor((totalSecs % 3600) / 60);
    return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  }
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

/** Human-readable provider display name. */
export function formatProviderLabel(provider: string): string {
  switch (provider.toLowerCase()) {
    case "claude":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "agy":
    case "antigravity":
      return "Antigravity";
    case "grok":
      return "Grok";
    default:
      return provider || "Agent";
  }
}

/** Formats the countdown line for a queued entry in the drawer. */
export function formatEntryCountdown(entry: CooldownEntry, nowMs: number): string {
  if (entry.status === "resuming") {
    return "Resuming…";
  }
  const remaining = Math.max(0, entry.scheduled_resume_at_ms - nowMs);
  const timeText = formatCooldownRemaining(remaining);
  if (entry.fallback_eligible) {
    return `Resumes in ${timeText} · Fallback eligible`;
  }
  if (entry.stagger_slot > 1 && entry.stagger_offset_secs > 0) {
    return `Resumes in ${timeText} (slot ${entry.stagger_slot}, +${entry.stagger_offset_secs}s stagger)`;
  }
  return `Resumes in ${timeText} (slot ${entry.stagger_slot})`;
}
