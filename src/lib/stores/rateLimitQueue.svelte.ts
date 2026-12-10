import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const RATE_LIMIT_QUEUE_EVENT = "rate-limit-queue-updated";

export type RateLimitTargetKind = "mavi" | "terminal";

export interface RateLimitQueueEntry {
  session_id: string;
  provider: string;
  conversation_id?: string | null;
  resume_at_ms: number;
  priority: number;
  target_kind: RateLimitTargetKind;
  title?: string | null;
  repo_path?: string | null;
  enqueued_at_ms: number;
  attempts: number;
  stale_requires_confirm: boolean;
  last_error?: string | null;
}

export interface ProviderResumePolicy {
  provider: string;
  auto_resume_enabled: boolean;
  max_attempts: number;
  stagger_interval_ms: number;
}

export interface RateLimitQueueSnapshot {
  entries: RateLimitQueueEntry[];
  paused: boolean;
  policies: ProviderResumePolicy[];
  stale_count: number;
  next_resume_at_ms?: number | null;
  server_now_ms: number;
}

export interface SessionQueueStatus {
  entry: RateLimitQueueEntry;
  rank: number;
  remainingMs: number;
}

export function defaultPolicyFor(provider: string): ProviderResumePolicy {
  return {
    provider,
    auto_resume_enabled: true,
    max_attempts: 3,
    stagger_interval_ms: 4_000,
  };
}

export function emptyRateLimitSnapshot(now = Date.now()): RateLimitQueueSnapshot {
  return {
    entries: [],
    paused: false,
    policies: [defaultPolicyFor("claude"), defaultPolicyFor("codex")],
    stale_count: 0,
    next_resume_at_ms: null,
    server_now_ms: now,
  };
}

export function formatCountdown(remainingMs: number): string {
  const totalSec = Math.max(0, Math.ceil(remainingMs / 1000));
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  if (h > 0) {
    return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

class RateLimitQueueStore {
  snapshot = $state<RateLimitQueueSnapshot>(emptyRateLimitSnapshot());
  drawerOpen = $state(false);
  nowMs = $state(Date.now());
  busySessionId = $state<string | null>(null);
  error = $state<string | null>(null);
  selectedPolicyProvider = $state<string>("claude");

  private initialized = false;
  private unlisten: UnlistenFn | null = null;
  private ticker: ReturnType<typeof setInterval> | null = null;

  get totalCount(): number {
    return this.snapshot.entries.length;
  }

  get staleCount(): number {
    return this.snapshot.stale_count;
  }

  get paused(): boolean {
    return this.snapshot.paused;
  }

  get nextWakeupRemainingMs(): number {
    const next = this.snapshot.next_resume_at_ms;
    return next == null ? 0 : Math.max(0, next - this.nowMs);
  }

  get activePolicy(): ProviderResumePolicy {
    return (
      this.snapshot.policies.find((p) => p.provider === this.selectedPolicyProvider) ??
      this.snapshot.policies[0] ??
      defaultPolicyFor(this.selectedPolicyProvider)
    );
  }

  entryForSession(sessionId: string): SessionQueueStatus | null {
    const target = this.snapshot.entries.find(
      (e) => e.session_id === sessionId || (e.conversation_id != null && e.conversation_id === sessionId),
    );
    if (!target) return null;
    const providerKey = target.provider.toLowerCase();
    const siblings = this.snapshot.entries
      .filter((e) => e.provider.toLowerCase() === providerKey)
      .sort((a, b) => a.priority - b.priority || a.resume_at_ms - b.resume_at_ms || a.enqueued_at_ms - b.enqueued_at_ms);
    const idx = siblings.findIndex((e) => e.session_id === target.session_id);
    const policy =
      this.snapshot.policies.find((p) => p.provider.toLowerCase() === providerKey) ??
      defaultPolicyFor(providerKey);
    const nonStale = siblings.filter((e) => !e.stale_requires_confirm).map((e) => e.resume_at_ms);
    const baseMs = nonStale.length > 0 ? Math.min(...nonStale) : this.nowMs;
    const effective = target.stale_requires_confirm
      ? target.resume_at_ms
      : Math.max(target.resume_at_ms, baseMs + Math.max(0, idx) * policy.stagger_interval_ms);
    return {
      entry: target,
      rank: idx + 1,
      remainingMs: Math.max(0, effective - this.nowMs),
    };
  }

  openDrawer() {
    this.drawerOpen = true;
    this.nowMs = Date.now();
  }

  closeDrawer() {
    this.drawerOpen = false;
  }

  toggleDrawer() {
    this.drawerOpen = !this.drawerOpen;
    if (this.drawerOpen) this.nowMs = Date.now();
  }

  setSelectedPolicyProvider(provider: string) {
    this.selectedPolicyProvider = provider;
  }

  applySnapshot(next: RateLimitQueueSnapshot) {
    this.snapshot = next;
    this.nowMs = Date.now();
    this.error = null;
    this.ensureTicker();
  }

  private ensureTicker() {
    if (typeof window === "undefined") return;
    if (this.snapshot.entries.length > 0 && !this.ticker) {
      this.ticker = setInterval(() => {
        this.nowMs = Date.now();
      }, 1000);
    } else if (this.snapshot.entries.length === 0 && this.ticker) {
      clearInterval(this.ticker);
      this.ticker = null;
    }
  }

  async init(): Promise<void> {
    if (this.initialized) return;
    this.initialized = true;
    if (!isTauriRuntime()) return;
    try {
      this.unlisten = await listen<RateLimitQueueSnapshot>(RATE_LIMIT_QUEUE_EVENT, (event) => {
        if (event.payload) this.applySnapshot(event.payload);
      });
      await this.refresh();
    } catch (err) {
      this.error = err instanceof Error ? err.message : String(err);
    }
  }

  dispose() {
    this.unlisten?.();
    this.unlisten = null;
    if (this.ticker) {
      clearInterval(this.ticker);
      this.ticker = null;
    }
    this.initialized = false;
  }

  async refresh(): Promise<RateLimitQueueSnapshot> {
    const snap = await invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_list");
    this.applySnapshot(snap);
    return snap;
  }
}

export const rateLimitQueueStore = new RateLimitQueueStore();
