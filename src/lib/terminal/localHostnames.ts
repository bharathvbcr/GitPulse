// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * This machine's own names for the terminal's OSC 7 host check, and the
 * per-tab tracker that applies an OSC 7 cwd only when its `file://` host is
 * this machine (spec 004 [T-04]).
 *
 * The names come from the backend (`cmd_terminal_local_hostnames`), whose
 * `alerts::scan` owns them for the PTY scanner too, so the two parsers agree.
 * They are cached for the app and asked for again when a named host misses:
 * macOS can rename the machine when the network changes, and a shell started
 * after that reports the new name.
 *
 * Until the first answer arrives the list is unknown (`null`), and an
 * unknown list skips the host check, as `parseOsc7Path` documents: Waylode's
 * own shell integration reports `file://$HOST/...`, and `resolveOsc7Subdir`
 * still confines the result to the tab's repository. A hostname the backend
 * cannot read comes back as an empty list, which is known: then only an empty
 * host and `localhost` are local, as in the scanner.
 */

import { invoke } from "../ipc/invoke";
import { parseOsc7Path } from "./commandBlocks";

/** More names than a hostname, its short form and `.local` is not this answer. */
const MAX_NAMES = 16;
const MAX_NAME_CHARS = 255;

/** Validates the backend's answer. A malformed answer is no answer (`null`). */
export function parseLocalHostnames(raw: unknown): string[] | null {
  if (!Array.isArray(raw) || raw.length > MAX_NAMES) return null;
  const names: string[] = [];
  for (const value of raw) {
    if (typeof value !== "string" || !value || value.length > MAX_NAME_CHARS || value.includes("\0")) return null;
    names.push(value.toLowerCase());
  }
  return names;
}

export interface HostnameCache {
  /** The names known now, or `null` before any answer. */
  now(): readonly string[] | null;
  /**
   * Asks the backend again; concurrent calls share one request. A failed or
   * malformed answer keeps what was known. Resolves to the names known after.
   */
  refresh(): Promise<readonly string[] | null>;
}

export function createHostnameCache(load: () => Promise<unknown>): HostnameCache {
  let names: readonly string[] | null = null;
  let inflight: Promise<readonly string[] | null> | null = null;
  return {
    now: () => names,
    refresh() {
      if (inflight) return inflight;
      const run = (async () => {
        try {
          const parsed = parseLocalHostnames(await load());
          if (parsed) names = parsed;
        } catch {
          // Keep what was known; the next miss asks again.
        }
        return names;
      })();
      inflight = run;
      void run.finally(() => {
        if (inflight === run) inflight = null;
      });
      return run;
    },
  };
}

/** The app's one cache: every terminal tab is on the same machine. */
export const localHostnames: HostnameCache = createHostnameCache(() => invoke<unknown>("cmd_terminal_local_hostnames"));

export interface Osc7Tracker {
  /** An OSC 7 payload from the tab's output. */
  onPayload(payload: string): void;
}

/**
 * Applies a tab's OSC 7 cwd through `apply` when it names this machine.
 *
 * A named host the cached names do not match is asked about once more before
 * the cwd is dropped. A newer OSC 7 supersedes a retry still waiting, and a
 * retry that resolves after the tab is gone (`isLive`) applies nothing.
 */
export function createOsc7Tracker(
  cache: HostnameCache,
  apply: (path: string) => void,
  isLive: () => boolean,
): Osc7Tracker {
  let generation = 0;
  return {
    onPayload(payload: string): void {
      const gen = ++generation;
      const names = cache.now();
      if (names === null) void cache.refresh();
      const path = parseOsc7Path(payload, names);
      if (path) {
        apply(path);
        return;
      }
      // Dropped for a reason other than its host: nothing to ask about.
      if (names === null || parseOsc7Path(payload, null) === null) return;
      void cache.refresh().then((fresh) => {
        if (!isLive() || gen !== generation) return;
        const retried = parseOsc7Path(payload, fresh);
        if (retried) apply(retried);
      });
    },
  };
}
