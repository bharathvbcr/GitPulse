/**
 * Tracks scheduled rate-limit auto-resumes across Mavi and hosted terminal
 * sessions, synchronized with `ResumeScheduler` in the Tauri backend.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";

export const RATE_LIMIT_RESUME_EVENT = "rate-limit-resume-updated";

/** Mirrors `ResumeKind` in src-tauri/src/workbench/resume_scheduler.rs. */
export type ResumeKind = "mavi" | "terminal";

export interface ScheduledResume {
  readonly session_id: string;
  readonly kind: ResumeKind;
  readonly provider: string;
  readonly provider_session_id?: string | null;
  readonly resume_at_ms: number;
  readonly reset_at_ms: number;
  readonly stagger_offset_ms: number;
  readonly attempt: number;
  readonly max_attempts: number;
  readonly active_permits: number;
  readonly reason?: string | null;
}

/** Formats a remaining countdown in fixed-width `mm:ss` (or `h:mm:ss` when >= 1 hour). */
export function formatCountdown(resumeAtMs: number, nowMs: number): string {
  const remainingSec = Math.max(0, Math.ceil((resumeAtMs - nowMs) / 1000));
  const hours = Math.floor(remainingSec / 3600);
  const minutes = Math.floor((remainingSec % 3600) / 60);
  const seconds = remainingSec % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${pad(minutes)}:${pad(seconds)}`;
}

/** Human-readable provider display name for countdown banners and strips. */
export function providerLabel(provider: string): string {
  const clean = provider.trim().toLowerCase();
  if (clean === "claude" || clean === "anthropic") return "Claude";
  if (clean === "codex" || clean === "openai") return "Codex";
  if (clean === "gemini" || clean === "google") return "Gemini";
  if (!clean) return "Provider";
  return clean.charAt(0).toUpperCase() + clean.slice(1);
}

class RateLimitResumeStore {
  items = $state<Record<string, ScheduledResume>>({});
  #init: Promise<void> | null = null;
  #unlisten: UnlistenFn | null = null;

  init(): Promise<void> {
    this.#init ??= this.#start().catch(() => {
      this.#init = null;
    });
    return this.#init;
  }

  async #start(): Promise<void> {
    if (!this.#unlisten) {
      this.#unlisten = await listen<ScheduledResume[]>(RATE_LIMIT_RESUME_EVENT, (event) => {
        this.#replace(event.payload ?? []);
      });
    }
    const list = await invoke<ScheduledResume[]>("cmd_rate_limit_resumes_list");
    this.#replace(list ?? []);
  }

  #replace(list: readonly ScheduledResume[]): void {
    const next: Record<string, ScheduledResume> = {};
    for (const item of list) {
      if (item && typeof item.session_id === "string") {
        next[item.session_id] = item;
      }
    }
    this.items = next;
  }

  forSession(sessionId: string | null | undefined): ScheduledResume | null {
    if (!sessionId) return null;
    return this.items[sessionId] ?? null;
  }

  hasAny(): boolean {
    return Object.keys(this.items).length > 0;
  }

  async cancel(sessionId: string): Promise<boolean> {
    const removed = await invoke<boolean>("cmd_rate_limit_resume_cancel", { sessionId });
    if (this.items[sessionId]) {
      const next = { ...this.items };
      delete next[sessionId];
      this.items = next;
    }
    return removed;
  }

  async resumeNow(sessionId: string): Promise<boolean> {
    // The backend answers with the resumed entry (or rejects), not a boolean.
    await invoke<ScheduledResume>("cmd_rate_limit_resume_now", { sessionId });
    const triggered = true;
    if (this.items[sessionId]) {
      const next = { ...this.items };
      delete next[sessionId];
      this.items = next;
    }
    return triggered;
  }

  /** Test-only helper to seed state without IPC. */
  _setForTest(list: readonly ScheduledResume[]): void {
    this.#replace(list);
  }
}

export const rateLimitResumeStore = new RateLimitResumeStore();
