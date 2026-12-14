/**
 * Shared singleton dispatch hubs for mounted `TerminalSession` instances.
 *
 * Mounting N terminal sessions used to allocate N `MutationObserver` instances
 * on `document.documentElement` and N Tauri `listen("gitpulse-peer-inbox", ...)`
 * IPC listeners. These hubs multiplex all mounted sessions over a single
 * observer and a single Tauri event listener, tearing both down cleanly when
 * the last subscriber unmounts.
 */

import { listen as defaultListen } from "@tauri-apps/api/event";
import { isTauri as defaultIsTauri } from "../platform";
import { parsePeerWake, type PeerWake } from "./peerInbox";

export interface ThemeObserverHubDeps {
  getTarget?: () => Node | null;
  createObserver?: (callback: MutationCallback) => Pick<MutationObserver, "observe" | "disconnect">;
}

/**
 * Creates a reference-counted `MutationObserver` hub watching `class` and
 * `style` attribute mutations on `document.documentElement`.
 */
export function createThemeObserverHub(deps: ThemeObserverHubDeps = {}) {
  const getTarget = deps.getTarget ?? (() => (typeof document === "undefined" ? null : document.documentElement));
  const createObserver =
    deps.createObserver ??
    ((callback: MutationCallback) =>
      typeof MutationObserver === "undefined" ? null : new MutationObserver(callback));

  const listeners = new Set<() => void>();
  let observer: Pick<MutationObserver, "observe" | "disconnect"> | null = null;

  const dispatch = () => {
    for (const listener of [...listeners]) {
      try {
        listener();
      } catch {
        // Isolate individual session theme failures so sibling terminals still update.
      }
    }
  };

  const ensureStarted = () => {
    if (observer !== null) return;
    const target = getTarget();
    if (!target) return;
    const next = createObserver(dispatch);
    if (!next) return;
    next.observe(target, { attributes: true, attributeFilter: ["class", "style"] });
    observer = next;
  };

  const stopIfEmpty = () => {
    if (listeners.size > 0 || observer === null) return;
    observer.disconnect();
    observer = null;
  };

  return {
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      if (listeners.size === 1) ensureStarted();
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        listeners.delete(listener);
        stopIfEmpty();
      };
    },
    get subscriberCount(): number {
      return listeners.size;
    },
    get active(): boolean {
      return observer !== null;
    },
  };
}

export interface PeerInboxHubDeps {
  isTauri?: () => boolean;
  listen?: (
    event: string,
    handler: (event: { payload: unknown }) => void,
  ) => Promise<() => void>;
}

/**
 * Creates a reference-counted Tauri `"gitpulse-peer-inbox"` dispatch hub.
 * Parses each incoming `PeerWake` payload once and fans it out to all
 * subscribed sessions, unlistening when the subscriber count returns to zero
 * (including if all subscribers leave before `listen()` resolves).
 */
export function createPeerInboxHub(deps: PeerInboxHubDeps = {}) {
  const isTauri = deps.isTauri ?? defaultIsTauri;
  const listen = deps.listen ?? defaultListen;

  const listeners = new Set<(wake: PeerWake) => void>();
  let unlisten: (() => void) | null = null;
  let generation = 0;
  let listening = false;

  const start = () => {
    if (listening || !isTauri()) return;
    listening = true;
    const token = ++generation;
    void listen("gitpulse-peer-inbox", (event) => {
      const wake = parsePeerWake(event.payload);
      if (!wake) return;
      for (const listener of [...listeners]) {
        try {
          listener(wake);
        } catch {
          // Isolate individual session failures so other sessions still receive wakes.
        }
      }
    })
      .then((stop) => {
        if (token !== generation || listeners.size === 0) {
          stop();
          return;
        }
        unlisten = stop;
      })
      .catch(() => {
        if (token === generation) listening = false;
      });
  };

  const stopIfEmpty = () => {
    if (listeners.size > 0) return;
    generation += 1;
    listening = false;
    if (unlisten !== null) {
      const stop = unlisten;
      unlisten = null;
      stop();
    }
  };

  return {
    subscribe(listener: (wake: PeerWake) => void): () => void {
      listeners.add(listener);
      if (listeners.size === 1) start();
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        listeners.delete(listener);
        stopIfEmpty();
      };
    },
    get subscriberCount(): number {
      return listeners.size;
    },
    get active(): boolean {
      return listening;
    },
  };
}

export const themeObserverHub = createThemeObserverHub();
export const peerInboxHub = createPeerInboxHub();

export function subscribeThemeMutations(listener: () => void): () => void {
  return themeObserverHub.subscribe(listener);
}

export function subscribePeerInbox(listener: (wake: PeerWake) => void): () => void {
  return peerInboxHub.subscribe(listener);
}
