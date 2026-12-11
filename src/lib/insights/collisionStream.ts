/**
 * Shared subscription owner for pushed `insights:collision-risk` events.
 *
 * Follows the `ptyBus` pattern so `TerminalPanel.svelte` never owns a direct
 * `@tauri-apps/api/event` listener: one process-wide subscription routes
 * validated `CollisionRisk` payloads to active subscribers scoped by
 * `repoPath`, hydrates once on mount, and re-hydrates on visibility
 * transitions or event-stream reconnection.
 */

import { listen as tauriListen } from "@tauri-apps/api/event";
import { getCollisionRisk } from "./client";
import type { CollisionRisk } from "./types";
import { validateWorkResponse } from "../work/contracts";

/** Tauri event emitted by the backend collision push service. */
export const COLLISION_RISK_EVENT = "insights:collision-risk";

/** Payload delivered on `insights:collision-risk`. */
export interface CollisionRiskEvent {
  repoPath: string;
  risk: CollisionRisk;
}

/** Injectable subset of Tauri's `listen`, used by tests. */
export type CollisionEventListen = <T>(
  event: string,
  handler: (event: { payload: T }) => void,
) => Promise<() => void>;

export interface CollisionStreamDeps {
  listen?: CollisionEventListen;
  getRisk?: (repoPath: string) => Promise<CollisionRisk>;
  onVisibilityVisible?: (handler: () => void) => () => void;
}

interface Subscriber {
  repoPath: string;
  key: string;
  onRisk: (risk: CollisionRisk | null) => void;
  hydrate: () => void;
}

/** Normalizes a repository path for event matching by stripping trailing separators. */
export function normalizeRepoKey(repoPath: string): string {
  const trimmed = repoPath.trim();
  if (trimmed === "/" || /^[A-Za-z]:[\\/]?$/.test(trimmed)) return trimmed;
  return trimmed.replace(/[\\/]+$/, "");
}

function defaultOnVisibilityVisible(handler: () => void): () => void {
  if (typeof document === "undefined" || typeof document.addEventListener !== "function") {
    return () => {};
  }
  const onChange = () => {
    if (document.visibilityState === "visible") handler();
  };
  document.addEventListener("visibilitychange", onChange);
  return () => document.removeEventListener("visibilitychange", onChange);
}

/**
 * Creates a shared collision-risk stream with one underlying Tauri event
 * listener, contract validation via `validateWorkResponse`, and automatic
 * re-hydration on visibility transitions and stream reconnection.
 */
export function createCollisionStream(deps: CollisionStreamDeps = {}) {
  const listenFn: CollisionEventListen = deps.listen ?? tauriListen;
  const getRiskFn = deps.getRisk ?? getCollisionRisk;
  const onVisibilityVisible = deps.onVisibilityVisible ?? defaultOnVisibilityVisible;

  const subscribers = new Set<Subscriber>();
  let unlisten: (() => void) | null = null;
  let listenGen = 0;
  let listening = false;

  function dispatch(payload: CollisionRiskEvent | null | undefined): void {
    if (!payload || typeof payload.repoPath !== "string") return;
    const key = normalizeRepoKey(payload.repoPath);
    let validated = false;
    for (const sub of subscribers) {
      if (sub.key !== key) continue;
      if (!validated) {
        try {
          validateWorkResponse("cmd_collision_risk", payload.risk);
          validated = true;
        } catch {
          return;
        }
      }
      sub.onRisk(payload.risk);
    }
  }

  function ensureListening(): void {
    if (listening || subscribers.size === 0) return;
    listening = true;
    const gen = ++listenGen;
    void listenFn<CollisionRiskEvent>(COLLISION_RISK_EVENT, (event) => {
      if (gen !== listenGen) return;
      dispatch(event.payload);
    })
      .then((stop) => {
        if (gen !== listenGen || subscribers.size === 0) {
          stop();
          return;
        }
        unlisten = stop;
      })
      .catch(() => {
        if (gen === listenGen) {
          listening = false;
          unlisten = null;
        }
      });
  }

  function teardownIfEmpty(): void {
    if (subscribers.size > 0) return;
    listenGen += 1;
    listening = false;
    const stop = unlisten;
    unlisten = null;
    if (stop) stop();
  }

  return {
    /**
     * Hydrates `repoPath` once, subscribes to `insights:collision-risk` events
     * for `repoPath`, and re-hydrates when the document transitions to visible
     * or the stream reconnects. Returns an unsubscribe cleanup function.
     */
    attach(repoPath: string, onRisk: (risk: CollisionRisk | null) => void): () => void {
      let cancelled = false;
      let hydrateSeq = 0;
      const key = normalizeRepoKey(repoPath);

      const hydrate = () => {
        const seq = ++hydrateSeq;
        void getRiskFn(repoPath)
          .then((risk) => {
            if (cancelled || seq !== hydrateSeq) return;
            validateWorkResponse("cmd_collision_risk", risk);
            onRisk(risk);
          })
          .catch(() => {
            if (cancelled || seq !== hydrateSeq) return;
            onRisk(null);
          });
      };

      const sub: Subscriber = {
        repoPath,
        key,
        onRisk: (risk) => {
          if (!cancelled) onRisk(risk);
        },
        hydrate,
      };

      subscribers.add(sub);
      ensureListening();
      hydrate();
      const stopVisibility = onVisibilityVisible(() => {
        if (!cancelled) hydrate();
      });

      return () => {
        cancelled = true;
        subscribers.delete(sub);
        stopVisibility();
        teardownIfEmpty();
      };
    },

    /** Re-establishes the event listener and re-hydrates every active subscriber. */
    reconnect(): void {
      if (subscribers.size === 0) return;
      listenGen += 1;
      listening = false;
      const stop = unlisten;
      unlisten = null;
      if (stop) stop();
      ensureListening();
      for (const sub of subscribers) {
        sub.hydrate();
      }
    },

    /** Active subscriber count, exposed for lifecycle tests. */
    subscriberCount(): number {
      return subscribers.size;
    },
  };
}

export const collisionStream = createCollisionStream();

/** Subscribes `TerminalPanel` to hydrated and pushed collision risk for `repoPath`. */
export function subscribeTerminalCollisionRisk(
  repoPath: string,
  onRisk: (risk: CollisionRisk | null) => void,
): () => void {
  return collisionStream.attach(repoPath, onRisk);
}
