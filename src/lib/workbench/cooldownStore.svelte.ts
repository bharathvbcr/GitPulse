/**
 * Unified reactive store for active Mavi and Terminal provider cooldowns
 * backed by `src-tauri/src/workbench/cooldown_scheduler.rs`.
 */
import { listen } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { diagnostics } from "../diagnostics/diagnostics";
import { formatError } from "../ui/formatError";
import {
  reopenSessionLedgerOffer,
  sessionLedgerStore,
} from "../terminal/sessionLedger";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import type {
  CooldownAction,
  CooldownResumeTerminalPayload,
  CooldownSnapshot,
} from "../mavi/types";

export const COOLDOWN_UPDATED_EVENT = "cooldown-updated";
export const COOLDOWN_RESUME_TERMINAL_EVENT = "cooldown-resume-terminal";

/** Formats remaining milliseconds as `MM:SS` (or `H:MM:SS` for >= 1 hour). */
export function formatCountdown(remainingMs: number): string {
  const totalSec = Math.max(0, Math.ceil(remainingMs / 1000));
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  if (hours > 0) return `${hours}:${pad(mins)}:${pad(secs)}`;
  return `${pad(mins)}:${pad(secs)}`;
}

/** Formats remaining milliseconds compactly for rail badges (e.g. `14m`, `45s`, `1h 5m`). */
export function formatCompactRemaining(remainingMs: number): string {
  const totalSec = Math.max(0, Math.ceil(remainingMs / 1000));
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.ceil(totalSec / 60);
  if (totalMin < 60) return `${totalMin}m`;
  const hours = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
}

/** Formats a Unix epoch ms timestamp as a short local clock time (e.g. `4:45 PM`). */
export function formatResetClock(epochMs: number): string {
  try {
    return new Date(epochMs).toLocaleTimeString([], {
      hour: "numeric",
      minute: "2-digit",
    });
  } catch {
    return "";
  }
}

/** Human-readable provider display name. */
export function providerDisplayName(provider: string): string {
  switch (provider.toLowerCase()) {
    case "claude":
      return "Claude";
    case "codex":
      return "Codex";
    case "agy":
    case "antigravity":
      return "Antigravity";
    default:
      return provider ? provider[0]!.toUpperCase() + provider.slice(1) : "Agent";
  }
}

/** Parses a wire reset value (epoch s/ms or ISO-8601 string) into Unix ms. */
export function parseResetTimestampMs(value: unknown, nowMs = Date.now()): number | null {
  if (typeof value === "number" && Number.isFinite(value) && value > 0) {
    const ms = value > 10_000_000_000 ? Math.round(value) : Math.round(value * 1000);
    return ms > nowMs - 60_000 ? ms : null;
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return null;
    if (/^\d+(\.\d+)?$/.test(trimmed)) {
      const n = Number(trimmed);
      if (Number.isFinite(n) && n > 0) {
        const ms = n > 10_000_000_000 ? Math.round(n) : Math.round(n * 1000);
        return ms > nowMs - 60_000 ? ms : null;
      }
    }
    const parsed = Date.parse(trimmed);
    if (Number.isFinite(parsed) && parsed > nowMs - 60_000) {
      return parsed;
    }
  }
  return null;
}

/** Best-effort extraction of reset timestamp or relative wait seconds from free-form banner/error text. */
export function parseResetFromText(
  text: string,
  nowMs = Date.now(),
): { resetsAtMs: number | null; retryAfterSeconds: number | null } {
  const isoMatch = /\b(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2}))\b/.exec(text);
  if (isoMatch) {
    const ms = parseResetTimestampMs(isoMatch[1], nowMs);
    if (ms !== null) return { resetsAtMs: ms, retryAfterSeconds: null };
  }

  let totalSecs = 0;
  const relRe = /\b(\d+)\s*(hours?|hrs?|h|minutes?|mins?|m|seconds?|secs?|s)\b/gi;
  let match: RegExpExecArray | null;
  while ((match = relRe.exec(text)) !== null) {
    const n = Number(match[1]);
    const unit = match[2]!.toLowerCase();
    if (!Number.isFinite(n) || n <= 0) continue;
    if (unit.startsWith("h")) totalSecs += n * 3600;
    else if (unit.startsWith("m")) totalSecs += n * 60;
    else if (unit.startsWith("s")) totalSecs += n;
  }
  if (totalSecs > 0) {
    return { resetsAtMs: null, retryAfterSeconds: Math.min(totalSecs, 86_400) };
  }

  return { resetsAtMs: null, retryAfterSeconds: null };
}

class CooldownStore {
  entries = $state<CooldownSnapshot[]>([]);
  nowMs = $state(Date.now());

  private initialized = false;
  private stopTicker: (() => void) | null = null;
  private unlisteners: (() => void)[] = [];

  get terminalCooldowns(): CooldownSnapshot[] {
    return this.entries.filter((e) => e.surface === "terminal");
  }

  get maviCooldowns(): CooldownSnapshot[] {
    return this.entries.filter((e) => e.surface === "mavi");
  }

  forSession(id: string | null | undefined): CooldownSnapshot | null {
    if (!id) return null;
    return this.entries.find((e) => e.id === id || e.target_id === id) ?? null;
  }

  remainingMs(snapshot: CooldownSnapshot): number {
    return Math.max(0, snapshot.resume_at_ms - this.nowMs);
  }

  private syncTicker(): void {
    if (this.entries.length > 0) {
      if (!this.stopTicker) {
        this.nowMs = Date.now();
        this.stopTicker = createAdaptiveTimer(() => {
          this.nowMs = Date.now();
        }, 1000);
      }
    } else if (this.stopTicker) {
      this.stopTicker();
      this.stopTicker = null;
    }
  }

  private setEntries(next: CooldownSnapshot[]): void {
    this.entries = next;
    this.nowMs = Date.now();
    this.syncTicker();
  }

  /** Test and visual-preview helper to inject cooldown entries without a Tauri backend. */
  setEntriesForPreview(next: CooldownSnapshot[]): void {
    this.setEntries(next);
  }

  init(): void {
    if (this.initialized) return;
    this.initialized = true;
    if (!isTauri()) return;

    void listen<CooldownSnapshot[]>(COOLDOWN_UPDATED_EVENT, (event) => {
      if (Array.isArray(event.payload)) {
        this.setEntries(event.payload);
      }
    })
      .then((unlisten) => this.unlisteners.push(unlisten))
      .catch((err) => {
        diagnostics.warn("cooldown", `Failed to subscribe to ${COOLDOWN_UPDATED_EVENT}: ${formatError(err)}`);
      });

    void listen<CooldownResumeTerminalPayload>(COOLDOWN_RESUME_TERMINAL_EVENT, (event) => {
      const terminalId = event.payload?.terminalId ?? event.payload?.id;
      if (!terminalId) return;
      const view = get(sessionLedgerStore);
      const offer = view.offers.find(
        (o) => o.terminal_id === terminalId && o.resumable && o.end_state === "rate_limited",
      );
      if (offer) {
        void reopenSessionLedgerOffer(offer);
      }
    })
      .then((unlisten) => this.unlisteners.push(unlisten))
      .catch((err) => {
        diagnostics.warn(
          "cooldown",
          `Failed to subscribe to ${COOLDOWN_RESUME_TERMINAL_EVENT}: ${formatError(err)}`,
        );
      });

    void invoke<CooldownSnapshot[]>("cmd_cooldown_list")
      .then((list) => {
        if (Array.isArray(list)) this.setEntries(list);
      })
      .catch((err) => {
        diagnostics.warn("cooldown", `Failed to load cooldowns: ${formatError(err)}`);
      });
  }

  async perform(id: string, action: CooldownAction): Promise<void> {
    if (!isTauri()) {
      if (action === "cancel" || action === "resume_now") {
        this.setEntries(this.entries.filter((e) => e.id !== id));
      } else if (action === "pause" || action === "unpause") {
        this.setEntries(
          this.entries.map((e) => (e.id === id ? { ...e, paused: action === "pause" } : e)),
        );
      }
      return;
    }
    try {
      await invoke("cmd_cooldown_action", { id, action });
    } catch (err) {
      diagnostics.warn("cooldown", `Cooldown action ${action} failed for ${id}: ${formatError(err)}`);
    }
  }

  resumeNow(id: string): Promise<void> {
    return this.perform(id, "resume_now");
  }

  togglePause(snapshot: CooldownSnapshot): Promise<void> {
    return this.perform(snapshot.id, snapshot.paused ? "unpause" : "pause");
  }

  cancel(id: string): Promise<void> {
    return this.perform(id, "cancel");
  }
}

export const cooldownStore = new CooldownStore();
