// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { validateWorkResponse } from "../work/contracts";
import type { CollisionRisk } from "./types";

/** Backend-emitted event carrying a coalesced collision-risk update for one repository. */
export const COLLISION_RISK_UPDATED_EVENT = "collision-risk-updated";

export interface CollisionRiskUpdatedPayload {
  repo_path: string;
  risk: CollisionRisk;
}

type EventListenFn = <T>(
  event: string,
  handler: (event: { payload: T }) => void,
) => Promise<UnlistenFn>;

interface Subscriber {
  repoPath: string;
  onUpdate: (risk: CollisionRisk) => void;
}

function parseCollisionUpdate(raw: unknown): CollisionRiskUpdatedPayload | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.repo_path !== "string" || !record.repo_path) return null;
  try {
    validateWorkResponse("cmd_collision_risk", record.risk);
  } catch {
    return null;
  }
  return {
    repo_path: record.repo_path,
    risk: record.risk as CollisionRisk,
  };
}

/**
 * Shared single-listener bus for `collision-risk-updated` events.
 *
 * Components subscribe per repository path without owning their own Tauri
 * event listener (preserving `TerminalPanel`'s single-bus lifecycle invariant).
 */
export function createCollisionEventBus(
  listenFn: EventListenFn = listen,
  isDesktop: () => boolean = isTauri,
) {
  const subscribers = new Set<Subscriber>();
  let unlisten: UnlistenFn | null = null;
  let starting: Promise<void> | null = null;

  function ensureListening(): void {
    if (unlisten || starting || !isDesktop()) return;
    starting = listenFn<unknown>(COLLISION_RISK_UPDATED_EVENT, (event) => {
      const parsed = parseCollisionUpdate(event.payload);
      if (!parsed) return;
      const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
      for (const sub of subscribers) {
        if (sameRepo(parsed.repo_path, sub.repoPath, pathOpts)) {
          sub.onUpdate(parsed.risk);
        }
      }
    })
      .then((stop) => {
        starting = null;
        if (subscribers.size === 0) {
          stop();
          return;
        }
        unlisten = stop;
      })
      .catch(() => {
        starting = null;
      });
  }

  function maybeStop(): void {
    if (subscribers.size > 0) return;
    if (unlisten) {
      const stop = unlisten;
      unlisten = null;
      stop();
    }
  }

  return {
    subscribe(repoPath: string, onUpdate: (risk: CollisionRisk) => void): () => void {
      const sub: Subscriber = { repoPath, onUpdate };
      subscribers.add(sub);
      ensureListening();
      return () => {
        subscribers.delete(sub);
        maybeStop();
      };
    },
  };
}

const defaultBus = createCollisionEventBus();

/** Subscribes to backend-pushed `collision-risk-updated` events for `repoPath`. */
export function subscribeCollisionRisk(
  repoPath: string,
  onUpdate: (risk: CollisionRisk) => void,
): () => void {
  return defaultBus.subscribe(repoPath, onUpdate);
}
