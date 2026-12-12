import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { toastStore } from "./toastStore";

export type RecoverySessionKind = "mavi" | "terminal";
export type RecoveryStatus = "queued" | "resuming" | "paused" | "failed";

export interface QueuedRecovery {
  readonly sessionId: string;
  readonly provider: string;
  readonly kind: RecoverySessionKind;
  readonly label: string;
  readonly subtitle: string | null;
  readonly queuedAtMs: number;
  readonly scheduledResumeAtMs: number;
  readonly jitterMs: number;
  readonly autoResume: boolean;
  readonly attempts: number;
  readonly maxAttempts: number;
  readonly status: RecoveryStatus;
  readonly promptIdle: boolean;
  readonly lastError: string | null;
}

export interface ProviderRecoverySnapshot {
  readonly provider: string;
  readonly inFlight: number;
  readonly maxConcurrent: number;
  readonly consecutive429s: number;
  readonly backoffRemainingMs: number;
  readonly resetAtMs: number | null;
  readonly autoResumeEnabled: boolean;
  readonly lastReason: string | null;
  readonly queued: QueuedRecovery[];
}

export interface RateGovernorSnapshot {
  readonly generatedAtMs: number;
  readonly providers: ProviderRecoverySnapshot[];
}

export interface RateGovernorNotice {
  readonly sessionId: string;
  readonly provider: string;
  readonly kind: RecoverySessionKind;
  readonly level: "info" | "warning" | "error";
  readonly message: string;
}

export interface QueuedSessionLookup {
  readonly provider: ProviderRecoverySnapshot;
  readonly item: QueuedRecovery;
  /** 1-based position in this provider's recovery queue. */
  readonly rank: number;
}

const EMPTY_SNAPSHOT: RateGovernorSnapshot = {
  generatedAtMs: 0,
  providers: [],
};

export function providerDisplayName(provider: string): string {
  const normalized = provider.trim().toLowerCase();
  if (normalized === "claude" || normalized === "anthropic") return "Claude";
  if (normalized === "codex" || normalized === "openai") return "Codex";
  if (!normalized) return "Provider";
  return normalized.charAt(0).toUpperCase() + normalized.slice(1);
}

export function formatCountdown(ms: number): string {
  const totalSeconds = Math.max(0, Math.ceil(ms / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function formatClockTime(unixMs: number): string {
  try {
    return new Date(unixMs).toLocaleTimeString([], {
      hour: "numeric",
      minute: "2-digit",
    });
  } catch {
    return "";
  }
}

export function formatJitter(jitterMs: number): string {
  const secs = Math.max(0, Math.round(jitterMs / 1000));
  return `+${secs}s jitter`;
}

export function computeProviderRemainingMs(
  provider: ProviderRecoverySnapshot,
  snapshotGeneratedAtMs: number,
  nowMs: number,
): number {
  if (provider.resetAtMs !== null && provider.resetAtMs > 0) {
    return Math.max(0, provider.resetAtMs - nowMs);
  }
  if (provider.backoffRemainingMs > 0 && snapshotGeneratedAtMs > 0) {
    const elapsed = Math.max(0, nowMs - snapshotGeneratedAtMs);
    return Math.max(0, provider.backoffRemainingMs - elapsed);
  }
  return Math.max(0, provider.backoffRemainingMs);
}

class RateGovernorStore {
  snapshot = $state<RateGovernorSnapshot>(EMPTY_SNAPSHOT);
  drawerOpen = $state(false);
  nowMs = $state(Date.now());
  busySessions = $state<ReadonlySet<string>>(new Set());

  private refCount = 0;
  private unlisteners: UnlistenFn[] = [];
  private stopTicker: (() => void) | null = null;

  get providers(): readonly ProviderRecoverySnapshot[] {
    return this.snapshot.providers;
  }

  get totalQueued(): number {
    let count = 0;
    for (const p of this.snapshot.providers) {
      count += p.queued.length;
    }
    return count;
  }

  get hasActiveCooldownOrQueue(): boolean {
    for (const p of this.snapshot.providers) {
      if (
        p.queued.length > 0 ||
        !p.autoResumeEnabled ||
        computeProviderRemainingMs(p, this.snapshot.generatedAtMs, this.nowMs) > 0
      ) {
        return true;
      }
    }
    return false;
  }

  get primaryProvider(): ProviderRecoverySnapshot | null {
    for (const p of this.snapshot.providers) {
      if (p.queued.length > 0) return p;
    }
    for (const p of this.snapshot.providers) {
      if (computeProviderRemainingMs(p, this.snapshot.generatedAtMs, this.nowMs) > 0) {
        return p;
      }
    }
    return this.snapshot.providers[0] ?? null;
  }

  remainingCooldownMs(provider: ProviderRecoverySnapshot): number {
    return computeProviderRemainingMs(provider, this.snapshot.generatedAtMs, this.nowMs);
  }

  remainingForItemMs(item: QueuedRecovery): number {
    return Math.max(0, item.scheduledResumeAtMs - this.nowMs);
  }

  queuedItemForSession(sessionId: string | null | undefined): QueuedSessionLookup | null {
    if (!sessionId) return null;
    for (const provider of this.snapshot.providers) {
      const idx = provider.queued.findIndex((item) => item.sessionId === sessionId);
      if (idx >= 0) {
        return {
          provider,
          item: provider.queued[idx]!,
          rank: idx + 1,
        };
      }
    }
    return null;
  }

  applySnapshot(next: RateGovernorSnapshot | null | undefined): void {
    if (!next || !Array.isArray(next.providers)) return;
    this.snapshot = next;
    this.nowMs = Date.now();
  }

  openDrawer(): void {
    this.drawerOpen = true;
  }

  closeDrawer(): void {
    this.drawerOpen = false;
  }

  toggleDrawer(): void {
    this.drawerOpen = !this.drawerOpen;
  }

  start(): () => void {
    this.refCount += 1;
    if (this.refCount === 1) {
      this.stopTicker = createAdaptiveTimer(() => {
        if (this.snapshot.providers.length > 0 || this.drawerOpen) {
          this.nowMs = Date.now();
        }
      }, 1000);
      if (isTauri()) {
        void this.refresh();
        void this.bindEvents();
      }
    }
    return () => {
      this.refCount = Math.max(0, this.refCount - 1);
      if (this.refCount === 0) {
        if (this.stopTicker !== null) {
          this.stopTicker();
          this.stopTicker = null;
        }
        for (const unlisten of this.unlisteners) {
          try {
            unlisten();
          } catch {
            // ignore teardown errors
          }
        }
        this.unlisteners = [];
      }
    };
  }

  private async bindEvents(): Promise<void> {
    try {
      const unlistenSnapshot = await listen<RateGovernorSnapshot>(
        "rate-governor:snapshot",
        (event) => {
          if (event.payload) {
            this.applySnapshot(event.payload);
          }
        },
      );
      const unlistenNotice = await listen<RateGovernorNotice>(
        "rate-governor:notice",
        (event) => {
          const notice = event.payload;
          if (!notice?.message) return;
          if (notice.level === "error") toastStore.error(notice.message);
          else if (notice.level === "warning") toastStore.warning(notice.message);
          else toastStore.info(notice.message);
        },
      );
      if (this.refCount === 0) {
        unlistenSnapshot();
        unlistenNotice();
        return;
      }
      this.unlisteners.push(unlistenSnapshot, unlistenNotice);
    } catch {
      // Non-Tauri or test environment
    }
  }

  private setBusy(sessionId: string, busy: boolean): void {
    const next = new Set(this.busySessions);
    if (busy) next.add(sessionId);
    else next.delete(sessionId);
    this.busySessions = next;
  }

  async refresh(): Promise<RateGovernorSnapshot> {
    if (!isTauri()) return this.snapshot;
    try {
      const snap = await invoke<RateGovernorSnapshot | null>("cmd_rate_governor_snapshot");
      this.applySnapshot(snap);
      return this.snapshot;
    } catch {
      return this.snapshot;
    }
  }

  async resumeNow(sessionId: string): Promise<void> {
    this.setBusy(sessionId, true);
    try {
      if (isTauri()) {
        const snap = await invoke<RateGovernorSnapshot>("cmd_rate_governor_resume_now", {
          sessionId,
        });
        this.applySnapshot(snap);
      }
    } catch (err) {
      toastStore.error(
        `Couldn't resume session: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      this.setBusy(sessionId, false);
    }
  }

  async skipSession(sessionId: string): Promise<void> {
    this.setBusy(sessionId, true);
    try {
      if (isTauri()) {
        const snap = await invoke<RateGovernorSnapshot>("cmd_rate_governor_skip_session", {
          sessionId,
        });
        this.applySnapshot(snap);
      }
    } catch (err) {
      toastStore.error(
        `Couldn't remove session from recovery queue: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      this.setBusy(sessionId, false);
    }
  }

  async setSessionAutoResume(sessionId: string, enabled: boolean): Promise<void> {
    this.setBusy(sessionId, true);
    try {
      if (isTauri()) {
        const snap = await invoke<RateGovernorSnapshot>(
          "cmd_rate_governor_set_session_auto_resume",
          { sessionId, enabled },
        );
        this.applySnapshot(snap);
      }
    } catch (err) {
      toastStore.error(
        `Couldn't update auto-resume: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      this.setBusy(sessionId, false);
    }
  }

  async setProviderAutoResume(provider: string, enabled: boolean): Promise<void> {
    try {
      if (isTauri()) {
        const snap = await invoke<RateGovernorSnapshot>(
          "cmd_rate_governor_set_provider_auto_resume",
          { provider, enabled },
        );
        this.applySnapshot(snap);
      }
    } catch (err) {
      toastStore.error(
        `Couldn't update provider auto-resume: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  async reorderSession(sessionId: string, targetIndex: number): Promise<void> {
    this.setBusy(sessionId, true);
    try {
      if (isTauri()) {
        const snap = await invoke<RateGovernorSnapshot>("cmd_rate_governor_reorder_session", {
          sessionId,
          targetIndex,
        });
        this.applySnapshot(snap);
      }
    } catch (err) {
      toastStore.error(
        `Couldn't reorder recovery queue: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      this.setBusy(sessionId, false);
    }
  }
}

export const rateGovernorStore = new RateGovernorStore();
