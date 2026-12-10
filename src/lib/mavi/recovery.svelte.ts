/**
 * Centralized recovery controller for Mavi's workspace surfaces: host startup,
 * transcript replay, message sending, queued sends, and on-demand file diffs.
 *
 * Only idempotent read operations (`host` and `replay`) schedule bounded
 * automatic exponential backoff retries. Mutating operations (`send`, `queue`)
 * and on-demand diffs never auto-retry in the background.
 */

export type MaviRecoveryScope = "host" | "replay" | "send" | "queue" | "diff";

export interface MaviRecoveryIssue {
  id: string;
  scope: MaviRecoveryScope;
  label: string;
  message: string;
  threadKey: string | null;
  sessionId: string | null;
  attempts: number;
  maxAttempts: number;
  nextRetryAt: number | null;
  retrying: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface MaviRecoveryReportOptions {
  id: string;
  scope: MaviRecoveryScope;
  label: string;
  message: string;
  threadKey?: string | null;
  sessionId?: string | null;
  retry?: () => Promise<void> | void;
}

export const HOST_RECOVERY_ID = "host";
export const replayRecoveryId = (key: string): string => `replay:${key}`;
export const sendRecoveryId = (key: string): string => `send:${key}`;
export const queueRecoveryId = (key: string): string => `queue:${key}`;
export const diffRecoveryId = (sessionId: string, path: string): string => `diff:${sessionId}:${path}`;

/** Bounded exponential backoff delays for idempotent host/replay reads. */
export const MAVI_RECOVERY_BACKOFF_MS = [2000, 4000, 8000] as const;
export const MAVI_RECOVERY_MAX_AUTO_ATTEMPTS = MAVI_RECOVERY_BACKOFF_MS.length;

function isAutoRetryScope(scope: MaviRecoveryScope): boolean {
  return scope === "host" || scope === "replay";
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export class MaviRecoveryController {
  issues = $state<Record<string, MaviRecoveryIssue>>({});
  #handlers = new Map<string, () => Promise<void> | void>();
  #timers = new Map<string, ReturnType<typeof setTimeout>>();
  #inFlight = new Set<string>();
  #reportTokens = new Map<string, number>();

  /** Active issues ordered with `host` first, then by creation time. */
  get list(): MaviRecoveryIssue[] {
    return Object.values(this.issues).sort((a, b) => {
      if (a.scope === "host" && b.scope !== "host") return -1;
      if (b.scope === "host" && a.scope !== "host") return 1;
      return a.createdAt - b.createdAt || a.id.localeCompare(b.id);
    });
  }

  get count(): number {
    return Object.keys(this.issues).length;
  }

  get retrying(): boolean {
    return Object.values(this.issues).some((issue) => issue.retrying);
  }

  /** Earliest scheduled automatic retry timestamp across all active issues. */
  get nextRetryAt(): number | null {
    let earliest: number | null = null;
    for (const issue of Object.values(this.issues)) {
      if (issue.nextRetryAt !== null && (earliest === null || issue.nextRetryAt < earliest)) {
        earliest = issue.nextRetryAt;
      }
    }
    return earliest;
  }

  get hasRetryable(): boolean {
    return Object.keys(this.issues).some((id) => this.#handlers.has(id));
  }

  has(id: string): boolean {
    return id in this.issues;
  }

  get(id: string): MaviRecoveryIssue | undefined {
    return this.issues[id];
  }

  canRetry(id: string): boolean {
    return this.#handlers.has(id);
  }

  report(options: MaviRecoveryReportOptions): MaviRecoveryIssue {
    const now = Date.now();
    const existing = this.issues[options.id];
    const autoRetry = isAutoRetryScope(options.scope);
    const maxAttempts = autoRetry ? MAVI_RECOVERY_MAX_AUTO_ATTEMPTS : 0;

    if (options.retry) this.#handlers.set(options.id, options.retry);
    else if (!existing) this.#handlers.delete(options.id);

    this.#reportTokens.set(options.id, (this.#reportTokens.get(options.id) ?? 0) + 1);

    const issue: MaviRecoveryIssue = existing
      ? {
          ...existing,
          scope: options.scope,
          label: options.label,
          message: options.message,
          threadKey: options.threadKey ?? existing.threadKey,
          sessionId: options.sessionId ?? existing.sessionId,
          maxAttempts,
          updatedAt: now,
        }
      : {
          id: options.id,
          scope: options.scope,
          label: options.label,
          message: options.message,
          threadKey: options.threadKey ?? null,
          sessionId: options.sessionId ?? null,
          attempts: 0,
          maxAttempts,
          nextRetryAt: null,
          retrying: false,
          createdAt: now,
          updatedAt: now,
        };

    this.issues[options.id] = issue;

    if (!this.#inFlight.has(options.id)) {
      if (autoRetry && this.#handlers.has(options.id) && issue.attempts < issue.maxAttempts) {
        this.#schedule(options.id);
      } else {
        this.#cancelTimer(options.id);
      }
    }

    return this.issues[options.id]!;
  }

  resolve(id: string): void {
    this.#remove(id);
  }

  dismiss(id: string): void {
    this.#remove(id);
  }

  dismissAll(): void {
    for (const id of Object.keys(this.issues)) this.#remove(id);
  }

  async retry(id: string): Promise<void> {
    await this.#runRetry(id, false);
  }

  async retryAll(): Promise<void> {
    const ids = this.list.filter((issue) => this.#handlers.has(issue.id)).map((issue) => issue.id);
    if (ids.length === 0) return;
    for (const id of ids) this.#cancelTimer(id);
    if (ids[0] === HOST_RECOVERY_ID) {
      await this.#runRetry(HOST_RECOVERY_ID, false);
      const remaining = ids.slice(1).filter((id) => id in this.issues && this.#handlers.has(id));
      await Promise.all(remaining.map((id) => this.#runRetry(id, false)));
      return;
    }
    await Promise.all(ids.map((id) => this.#runRetry(id, false)));
  }

  clearThread(threadKey: string, sessionId?: string | null): void {
    const diffPrefix = sessionId ? `diff:${sessionId}:` : null;
    for (const issue of Object.values(this.issues)) {
      if (
        issue.threadKey === threadKey ||
        (sessionId && issue.sessionId === sessionId) ||
        (diffPrefix && issue.id.startsWith(diffPrefix))
      ) {
        this.#remove(issue.id);
      }
    }
  }

  /** Cancels all pending automatic retry timers without discarding active issues. */
  disposeTimers(): void {
    for (const id of [...this.#timers.keys()]) {
      this.#cancelTimer(id);
    }
  }

  /** Clears all timers, handlers, and tracked issues. */
  reset(): void {
    for (const timer of this.#timers.values()) clearTimeout(timer);
    this.#timers.clear();
    this.#handlers.clear();
    this.#inFlight.clear();
    this.#reportTokens.clear();
    this.issues = {};
  }

  #remove(id: string): void {
    this.#cancelTimer(id);
    this.#handlers.delete(id);
    this.#reportTokens.delete(id);
    if (id in this.issues) delete this.issues[id];
  }

  #cancelTimer(id: string): void {
    const timer = this.#timers.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.#timers.delete(id);
    }
    const issue = this.issues[id];
    if (issue && issue.nextRetryAt !== null) {
      this.issues[id] = { ...issue, nextRetryAt: null };
    }
  }

  #schedule(id: string): void {
    this.#cancelTimer(id);
    const issue = this.issues[id];
    if (!issue || !isAutoRetryScope(issue.scope) || !this.#handlers.has(id)) return;
    if (issue.attempts >= issue.maxAttempts) return;
    const delay = MAVI_RECOVERY_BACKOFF_MS[issue.attempts] ?? MAVI_RECOVERY_BACKOFF_MS[MAVI_RECOVERY_BACKOFF_MS.length - 1];
    const nextRetryAt = Date.now() + delay;
    this.issues[id] = { ...issue, nextRetryAt };
    const timer = setTimeout(() => {
      this.#timers.delete(id);
      void this.#runRetry(id, true);
    }, delay);
    this.#timers.set(id, timer);
  }

  async #runRetry(id: string, automatic: boolean): Promise<void> {
    if (this.#inFlight.has(id)) return;
    const issue = this.issues[id];
    const handler = this.#handlers.get(id);
    if (!issue || !handler) return;

    this.#cancelTimer(id);
    this.#inFlight.add(id);
    const beforeToken = this.#reportTokens.get(id) ?? 0;
    const nextAttempts = automatic ? issue.attempts + 1 : issue.attempts;
    this.issues[id] = {
      ...issue,
      attempts: nextAttempts,
      nextRetryAt: null,
      retrying: true,
      updatedAt: Date.now(),
    };

    try {
      await handler();
      const current = this.issues[id];
      if (!current) return;
      const afterToken = this.#reportTokens.get(id) ?? 0;
      if (afterToken !== beforeToken) {
        // Handler caught and re-reported an error during this attempt.
        this.issues[id] = { ...current, retrying: false, updatedAt: Date.now() };
        if (isAutoRetryScope(current.scope) && current.attempts < current.maxAttempts) {
          this.#schedule(id);
        }
      } else {
        this.#remove(id);
      }
    } catch (error) {
      const current = this.issues[id];
      if (!current) return;
      this.issues[id] = {
        ...current,
        message: errorMessage(error),
        retrying: false,
        updatedAt: Date.now(),
      };
      if (isAutoRetryScope(current.scope) && current.attempts < current.maxAttempts) {
        this.#schedule(id);
      }
    } finally {
      this.#inFlight.delete(id);
    }
  }
}

export const maviRecovery = new MaviRecoveryController();
