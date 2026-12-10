import { isTauri } from "../platform";
import { diagnostics } from "../diagnostics/diagnostics";
import type { PermissionMode } from "../terminal/agentDefaults";
import {
  cooldownCancel,
  cooldownEnqueue,
  cooldownList,
  cooldownMarkOutcome,
  cooldownResumeNow,
  cooldownUpdatePolicy,
  onCooldownResume,
  onCooldownUpdated,
} from "./client";
import {
  emptyCooldownSnapshot,
  type CooldownEnqueueRequest,
  type CooldownPolicy,
  type CooldownQueueSnapshot,
  type CooldownResumeDispatch,
} from "./types";

class CooldownStore {
  snapshot = $state<CooldownQueueSnapshot>(emptyCooldownSnapshot());
  drawerOpen = $state(false);
  nowMs = $state(Date.now());
  busyIds = $state<Record<string, boolean>>({});
  lastError = $state<string | null>(null);

  private started = false;
  private unlistenUpdated: (() => void) | null = null;
  private unlistenResume: (() => void) | null = null;
  private clockTimer: ReturnType<typeof setInterval> | null = null;

  get entries() {
    return this.snapshot.entries;
  }

  get activeCount() {
    return this.snapshot.active_count;
  }

  get policy() {
    return this.snapshot.policy;
  }

  get sleepGuard() {
    return this.snapshot.sleep_guard;
  }

  get nextResumeAtMs(): number | null {
    return this.snapshot.next_resume_at_ms ?? null;
  }

  toggleDrawer() {
    this.drawerOpen = !this.drawerOpen;
  }

  openDrawer() {
    this.drawerOpen = true;
  }

  closeDrawer() {
    this.drawerOpen = false;
  }

  /** Initializes event subscriptions and loads persisted cooldown state. */
  async start(): Promise<void> {
    if (this.started) return;
    this.started = true;
    this.clockTimer = setInterval(() => {
      this.nowMs = Date.now();
    }, 1000);

    if (!isTauri()) return;

    try {
      this.snapshot = await cooldownList();
      this.nowMs = Date.now();
    } catch (error) {
      diagnostics.warn("cooldown", `failed to load cooldown queue: ${String(error)}`);
    }

    try {
      this.unlistenUpdated = await onCooldownUpdated((next) => {
        this.snapshot = next;
        this.nowMs = Date.now();
      });
      this.unlistenResume = await onCooldownResume((dispatch) => {
        void this.executeDispatch(dispatch);
      });
    } catch (error) {
      diagnostics.warn("cooldown", `failed to subscribe to cooldown events: ${String(error)}`);
    }
  }

  stop(): void {
    this.started = false;
    if (this.clockTimer) {
      clearInterval(this.clockTimer);
      this.clockTimer = null;
    }
    this.unlistenUpdated?.();
    this.unlistenUpdated = null;
    this.unlistenResume?.();
    this.unlistenResume = null;
  }

  /** Hydrates snapshot directly (used by tests and preview harnesses). */
  setSnapshot(next: CooldownQueueSnapshot): void {
    this.snapshot = next;
    this.nowMs = Date.now();
  }

  async refresh(): Promise<void> {
    if (!isTauri()) return;
    try {
      this.snapshot = await cooldownList();
      this.nowMs = Date.now();
      this.lastError = null;
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error);
    }
  }

  async enqueue(request: CooldownEnqueueRequest): Promise<void> {
    if (!isTauri()) return;
    try {
      await cooldownEnqueue(request);
      this.lastError = null;
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error);
    }
  }

  async cancel(entryId: string): Promise<void> {
    this.busyIds = { ...this.busyIds, [entryId]: true };
    try {
      if (isTauri()) {
        this.snapshot = await cooldownCancel(entryId);
      } else {
        const remaining = this.snapshot.entries.filter((e) => e.id !== entryId);
        this.snapshot = {
          ...this.snapshot,
          entries: remaining,
          active_count: remaining.length,
          next_resume_at_ms: remaining[0]?.scheduled_resume_at_ms ?? null,
          sleep_guard:
            remaining.length === 0
              ? { ...this.snapshot.sleep_guard, active: false, reason: "System sleep allowed (queue empty)" }
              : this.snapshot.sleep_guard,
        };
      }
      this.lastError = null;
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error);
    } finally {
      const next = { ...this.busyIds };
      delete next[entryId];
      this.busyIds = next;
    }
  }

  async resumeNow(entryId: string, useFallback = false): Promise<void> {
    this.busyIds = { ...this.busyIds, [entryId]: true };
    try {
      if (isTauri()) {
        await cooldownResumeNow(entryId, useFallback);
      } else {
        await this.cancel(entryId);
      }
      this.lastError = null;
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error);
    } finally {
      const next = { ...this.busyIds };
      delete next[entryId];
      this.busyIds = next;
    }
  }

  async updatePolicy(patch: Partial<CooldownPolicy>): Promise<void> {
    const nextPolicy: CooldownPolicy = {
      ...this.snapshot.policy,
      ...patch,
    };
    try {
      if (isTauri()) {
        this.snapshot = await cooldownUpdatePolicy(nextPolicy);
      } else {
        this.snapshot = {
          ...this.snapshot,
          policy: nextPolicy,
          sleep_guard: {
            ...this.snapshot.sleep_guard,
            enabled: nextPolicy.sleep_guard_enabled,
            active: nextPolicy.sleep_guard_enabled && this.snapshot.active_count > 0,
            reason: nextPolicy.sleep_guard_enabled
              ? this.snapshot.active_count > 0
                ? "Idle sleep prevented"
                : "System sleep allowed (queue empty)"
              : "System sleep allowed",
          },
        };
      }
      this.lastError = null;
    } catch (error) {
      this.lastError = error instanceof Error ? error.message : String(error);
    }
  }

  /** Executes a backend-dispatched resume or fallback handoff and reports outcome. */
  async executeDispatch(dispatch: CooldownResumeDispatch): Promise<void> {
    const { entry, action, fallback_target } = dispatch;
    try {
      if (entry.session_kind === "mavi") {
        const [{ maviStore }, { handoffToFallbackModel }] = await Promise.all([
          import("../mavi/store.svelte"),
          import("../mavi/handoff"),
        ]);
        const record =
          maviStore.record(entry.session_id) ??
          maviStore.records.find((r) => r.sessionId === entry.session_id);
        if (!record) {
          throw new Error(`Mavi thread ${entry.session_id} is no longer available.`);
        }
        if (action === "fallback") {
          const target = fallback_target ?? entry.fallback_target ?? this.snapshot.policy.fallback_target;
          const result = await handoffToFallbackModel(record.key, target);
          if (!result.ok) {
            throw new Error(result.reason);
          }
          if (isTauri()) {
            this.snapshot = await cooldownMarkOutcome(entry.id, "handed_off", null);
          }
          return;
        }
        await maviStore.resume(record.key, record.mode === "bypass");
        if (isTauri()) {
          this.snapshot = await cooldownMarkOutcome(entry.id, "resumed", null);
        }
        return;
      }

      // Terminal session resume: preserve repoPath, permission mode, and native_session_id.
      const [{ enqueueTaskTerminal }, { isPermissionMode }] = await Promise.all([
        import("../terminal/taskLaunches"),
        import("../terminal/agentDefaults"),
      ]);
      const provider =
        entry.provider === "codex" || entry.provider === "agy" ? entry.provider : "claude";
      const mode: PermissionMode | null = isPermissionMode(entry.permission_mode)
        ? entry.permission_mode
        : null;
      if (entry.repo_path && entry.native_session_id) {
        enqueueTaskTerminal({
          runId: "",
          repoPath: entry.repo_path,
          provider,
          title: entry.title,
          resume: {
            sessionId: entry.native_session_id,
            mode,
          },
        });
      }
      if (isTauri()) {
        this.snapshot = await cooldownMarkOutcome(entry.id, "resumed", null);
      }
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      this.lastError = msg;
      if (isTauri()) {
        try {
          this.snapshot = await cooldownMarkOutcome(entry.id, "failed", msg);
        } catch {
          /* best effort */
        }
      }
    }
  }
}

export const cooldownStore = new CooldownStore();
