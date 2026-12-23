// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Adaptive timer: runs a callback on a cadence that stretches under load and
 * stops while the page is in the background.
 */

import {
  addForegroundListener,
  readBackgroundDocument,
  removeForegroundListener,
} from "./foreground.ts";
import { decideCadence, readEventLoopDelay } from "./loadCadence.ts";

export interface AdaptiveHost {
  setTimeout(handler: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
  /** True while background work should stop. */
  isHidden(): boolean;
}

let cachedBrowserWindow: unknown = null;
let cachedBrowserDocument: unknown = null;
let cachedBrowserHost: AdaptiveHost | null = null;

/**
 * The real browser host, cached per `(window, document)` pair so every panel
 * shares one central timer scheduler while tests that stub globals get a clean
 * host automatically. A DOM-free caller gets null and the timer no-ops.
 */
export function browserAdaptiveHost(): AdaptiveHost | null {
  if (typeof window === "undefined" || typeof document === "undefined") return null;
  if (cachedBrowserHost && cachedBrowserWindow === window && cachedBrowserDocument === document) {
    return cachedBrowserHost;
  }
  cachedBrowserWindow = window;
  cachedBrowserDocument = document;
  cachedBrowserHost = {
    setTimeout: (handler, ms) => window.setTimeout(handler, ms),
    clearTimeout: (handle) => window.clearTimeout(handle as number),
    addEventListener: (type, listener) => addForegroundListener(document, window, type, listener),
    removeEventListener: (type, listener) => removeForegroundListener(type, listener),
    isHidden: () => readBackgroundDocument(),
  };
  return cachedBrowserHost;
}

export interface AdaptiveTimerOptions {
  maxMs?: number;
  /** Defaults to the process-wide sample the responsiveness probe writes. */
  readLag?: () => number;
  /**
   * Optional surface-visibility predicate. When it returns `false`, this
   * entry is skipped and buckets with no active entries do not arm timers.
   */
  isActive?: () => boolean;
}

interface ScheduledEntry {
  tick: () => void;
  isActive?: () => boolean;
  disposed: boolean;
}

interface CadenceBucket {
  key: string;
  baseMs: number;
  maxMs: number | undefined;
  readLag: () => number;
  handle: unknown;
  entries: Set<ScheduledEntry>;
}

const readLagIds = new WeakMap<() => number, number>();
let nextReadLagId = 1;

function bucketKey(baseMs: number, maxMs: number | undefined, readLag: () => number): string {
  let lagId = 0;
  if (readLag !== readEventLoopDelay) {
    let existing = readLagIds.get(readLag);
    if (existing === undefined) {
      existing = nextReadLagId++;
      readLagIds.set(readLag, existing);
    }
    lagId = existing;
  }
  return `${baseMs}:${maxMs ?? ""}:${lagId}`;
}

function hasActiveEntries(bucket: CadenceBucket): boolean {
  for (const entry of bucket.entries) {
    if (!entry.disposed && (!entry.isActive || entry.isActive())) return true;
  }
  return false;
}

class HostTimerScheduler {
  private readonly host: AdaptiveHost;
  private readonly buckets = new Map<string, CadenceBucket>();
  private listenersAttached = false;

  constructor(host: AdaptiveHost) {
    this.host = host;
  }

  private readonly onForeground = (): void => {
    if (this.host.isHidden()) {
      for (const bucket of this.buckets.values()) {
        this.clearBucket(bucket);
      }
      return;
    }
    for (const bucket of [...this.buckets.values()]) {
      // Hide clears the handle, so the show or focus that follows still ticks
      // once. A focus event that arrives while the bucket is already armed must
      // not catch up a second time.
      if (bucket.handle !== null || !hasActiveEntries(bucket)) continue;
      this.runBucket(bucket);
    }
  };

  private attachListeners(): void {
    if (this.listenersAttached) return;
    this.listenersAttached = true;
    this.host.addEventListener("visibilitychange", this.onForeground);
    this.host.addEventListener("focus", this.onForeground);
    this.host.addEventListener("blur", this.onForeground);
  }

  private detachListeners(): void {
    if (!this.listenersAttached) return;
    this.listenersAttached = false;
    this.host.removeEventListener("visibilitychange", this.onForeground);
    this.host.removeEventListener("focus", this.onForeground);
    this.host.removeEventListener("blur", this.onForeground);
  }

  private clearBucket(bucket: CadenceBucket): void {
    if (bucket.handle === null) return;
    this.host.clearTimeout(bucket.handle);
    bucket.handle = null;
  }

  private armBucket(bucket: CadenceBucket): void {
    if (bucket.handle !== null || this.host.isHidden() || !hasActiveEntries(bucket)) return;
    const decision = decideCadence({
      baseMs: bucket.baseMs,
      maxMs: bucket.maxMs,
      lagMs: bucket.readLag(),
      paused: false,
    });
    // A refused decision must not become a zero-delay timeout. Those spin.
    if (!decision.run || !Number.isFinite(decision.delayMs) || decision.delayMs <= 0) return;
    bucket.handle = this.host.setTimeout(() => {
      bucket.handle = null;
      if (this.host.isHidden() || bucket.entries.size === 0) return;
      this.runBucket(bucket);
    }, decision.delayMs);
  }

  private runBucket(bucket: CadenceBucket): void {
    let firstError: unknown;
    let threw = false;
    try {
      for (const entry of [...bucket.entries]) {
        if (entry.disposed) continue;
        if (entry.isActive && !entry.isActive()) continue;
        try {
          entry.tick();
        } catch (error) {
          if (!threw) {
            threw = true;
            firstError = error;
          }
        }
      }
    } finally {
      if (bucket.entries.size > 0 && !this.host.isHidden() && hasActiveEntries(bucket)) {
        this.armBucket(bucket);
      }
    }
    if (threw) throw firstError;
  }

  register(tick: () => void, baseMs: number, options: AdaptiveTimerOptions): () => void {
    if (!Number.isFinite(baseMs) || baseMs <= 0) return () => {};
    const readLag = options.readLag ?? readEventLoopDelay;
    const key = bucketKey(baseMs, options.maxMs, readLag);
    let bucket = this.buckets.get(key);
    if (!bucket) {
      bucket = {
        key,
        baseMs,
        maxMs: options.maxMs,
        readLag,
        handle: null,
        entries: new Set(),
      };
      this.buckets.set(key, bucket);
    }

    const entry: ScheduledEntry = {
      tick,
      isActive: options.isActive,
      disposed: false,
    };
    bucket.entries.add(entry);
    this.attachListeners();
    if (!this.host.isHidden()) {
      this.armBucket(bucket);
    }

    return () => {
      if (entry.disposed) return;
      entry.disposed = true;
      bucket.entries.delete(entry);
      if (bucket.entries.size === 0) {
        this.clearBucket(bucket);
        this.buckets.delete(bucket.key);
        if (this.buckets.size === 0) {
          this.detachListeners();
        }
      } else if (!hasActiveEntries(bucket)) {
        this.clearBucket(bucket);
      }
    };
  }
}

const hostSchedulers = new WeakMap<AdaptiveHost, HostTimerScheduler>();

function schedulerFor(host: AdaptiveHost): HostTimerScheduler {
  let scheduler = hostSchedulers.get(host);
  if (!scheduler) {
    scheduler = new HostTimerScheduler(host);
    hostSchedulers.set(host, scheduler);
  }
  return scheduler;
}

/**
 * Registers `tick` with the centralized, visibility-aware timer scheduler for
 * `host`. Callbacks sharing a cadence bucket coalesce onto one timer handle,
 * isolate exceptions per callback, and pause completely while the window is
 * hidden or the surface is inactive.
 */
export function createAdaptiveTimer(
  tick: () => void,
  baseMs: number,
  host: AdaptiveHost | null = browserAdaptiveHost(),
  options: AdaptiveTimerOptions = {},
): () => void {
  if (!host) return () => {};
  return schedulerFor(host).register(tick, baseMs, options);
}
