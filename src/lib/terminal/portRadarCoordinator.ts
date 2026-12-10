/**
 * Coordinates port-radar probing across all mounted onscreen terminal panes.
 *
 * Instead of each `TerminalSession` running its own `createAdaptiveTimer` and
 * issuing separate `cmd_terminal_listening_ports` IPC calls, panes register
 * here. One shared adaptive timer ticks while at least one onscreen pane is
 * registered, collects every pane due on that tick, and sends a single
 * `cmd_terminal_listening_ports_batch` IPC call so the backend performs at most
 * one host process-table scan per probe window.
 */

import { invoke } from "../ipc/invoke";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { PROBE_BASE_MS } from "./portRadarGate";

export interface PortRadarRegistration {
  /** Native terminal session ID to probe. */
  sessionId: string;
  /** Returns whether this pane is due to be probed at `now` (epoch ms). */
  isDue(now: number): boolean;
  /** Called synchronously right before a batched probe is dispatched for this pane. */
  onDispatched?(now: number): void;
  /** Called when the batched probe returns a listening-port list for `sessionId`. */
  onPorts(ports: number[]): void;
}

export interface PortRadarCoordinator {
  /** Registers an onscreen pane and returns an unsubscribe cleanup function. */
  register(entry: PortRadarRegistration): () => void;
  /** Number of currently registered onscreen panes (primarily for diagnostics/tests). */
  readonly size: number;
}

export interface PortRadarCoordinatorDeps {
  invokeBatch?: (sessionIds: string[]) => Promise<Record<string, number[]>>;
  createTimer?: (tick: () => void, baseMs: number) => () => void;
  now?: () => number;
  tickMs?: number;
}

function defaultInvokeBatch(sessionIds: string[]): Promise<Record<string, number[]>> {
  return invoke<Record<string, number[]>>("cmd_terminal_listening_ports_batch", { sessionIds });
}

export function createPortRadarCoordinator(
  deps: PortRadarCoordinatorDeps = {},
): PortRadarCoordinator {
  const invokeBatch = deps.invokeBatch ?? defaultInvokeBatch;
  const createTimer = deps.createTimer ?? ((tick, baseMs) => createAdaptiveTimer(tick, baseMs));
  const now = deps.now ?? Date.now;
  const tickMs = deps.tickMs ?? PROBE_BASE_MS;

  const entries = new Set<PortRadarRegistration>();
  const inFlightSessions = new Set<string>();
  let stopTimer: (() => void) | null = null;

  function ensureTimer(): void {
    if (stopTimer !== null || entries.size === 0) return;
    stopTimer = createTimer(runTick, tickMs);
  }

  function releaseTimerIfIdle(): void {
    if (entries.size > 0 || stopTimer === null) return;
    const stop = stopTimer;
    stopTimer = null;
    stop();
  }

  function runTick(): void {
    if (entries.size === 0) return;
    const timestamp = now();
    const dueEntries: PortRadarRegistration[] = [];
    const batchSessionIds: string[] = [];
    const seenSessionIds = new Set<string>();

    for (const entry of entries) {
      if (!entry.sessionId || inFlightSessions.has(entry.sessionId)) continue;
      if (!entry.isDue(timestamp)) continue;
      dueEntries.push(entry);
      if (!seenSessionIds.has(entry.sessionId)) {
        seenSessionIds.add(entry.sessionId);
        batchSessionIds.push(entry.sessionId);
      }
    }

    if (batchSessionIds.length === 0) return;

    for (const sessionId of batchSessionIds) {
      inFlightSessions.add(sessionId);
    }
    for (const entry of dueEntries) {
      entry.onDispatched?.(timestamp);
    }

    void invokeBatch(batchSessionIds)
      .then((result) => {
        if (!result || typeof result !== "object") return;
        for (const entry of dueEntries) {
          if (!entries.has(entry)) continue;
          const ports = result[entry.sessionId];
          if (Array.isArray(ports)) {
            entry.onPorts(ports);
          }
        }
      })
      .catch(() => {})
      .finally(() => {
        for (const sessionId of batchSessionIds) {
          inFlightSessions.delete(sessionId);
        }
      });
  }

  return {
    register(entry) {
      entries.add(entry);
      ensureTimer();
      return () => {
        entries.delete(entry);
        releaseTimerIfIdle();
      };
    },
    get size() {
      return entries.size;
    },
  };
}

/** Shared singleton coordinator used by all mounted `TerminalSession` panes. */
export const sharedPortRadarCoordinator = createPortRadarCoordinator();
