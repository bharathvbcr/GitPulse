// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { MenuState } from "./menuState";
import { refusedActionId, withoutRefusedActions } from "./menuContract";

/** Most distinct refused ids one session will strip before giving up and failing loudly. */
export const MAX_REFUSED_ACTIONS = 16;

/**
 * Wraps the native send so an id the native side refuses costs that one entry
 * rather than the whole menu.
 *
 * `MenuState::validate` refuses a payload whole when one id is unknown, and a
 * refusal applies nothing, so a single drifted id (the frontend registry
 * gaining a section Rust's table lacks) froze the menu bar, the tray and the
 * popover on stale data, once per tick, for as long as the app ran. The
 * refusal is now `menu_action_refused` with the id in `detail.id`; this strips
 * that id and resends, remembering it for every later payload, and reports
 * each id once through `refused`. Any other rejection is rethrown untouched.
 *
 * Bounded twice over: an id already stripped that is refused again (stripping
 * changed nothing) and the `MAX_REFUSED_ACTIONS`-th distinct id both rethrow,
 * so a native side that refuses everything ends in the caller's failure
 * path, not a loop.
 */
export function dropRefusedActions(
  send: (state: MenuState) => Promise<void>,
  refused: (id: string, error: unknown) => void,
): (state: MenuState) => Promise<void> {
  const stripped = new Set<string>();
  return async (state) => {
    for (;;) {
      try {
        await send(withoutRefusedActions(state, stripped));
        return;
      } catch (error) {
        const id = refusedActionId(error);
        if (id === null || stripped.has(id) || stripped.size >= MAX_REFUSED_ACTIONS) throw error;
        stripped.add(id);
        refused(id, error);
      }
    }
  };
}

/** One in-flight update and one latest value. A failure never becomes a successful dedup key. */
export function createMenuSync<T = MenuState>(send: (state: T) => Promise<void>, failed: (error: unknown) => void) {
  let pending: T | null = null;
  let running = false;
  let disposed = false;
  let lastApplied = "";
  let retry: ReturnType<typeof setTimeout> | null = null;
  let attempts = 0;
  async function drain() {
    if (running || disposed) return;
    running = true;
    try {
      while (pending !== null && !disposed) {
        const state = pending;
        pending = null;
        const key = JSON.stringify(state);
        if (key === lastApplied) continue;
        try {
          await send(state);
          lastApplied = key;
          attempts = 0;
        } catch (error) {
          if (disposed) return;
          failed(error);
          if (pending !== null && JSON.stringify(pending) !== key) {
            attempts = 0;
            continue;
          }
          // Retry transient startup failures twice. New state supersedes the retry.
          if (++attempts <= 2) {
            pending ??= state;
            retry = setTimeout(() => { retry = null; void drain(); }, 500 * attempts);
          }
          return;
        }
      }
    } finally { running = false; }
  }
  return {
    update(state: T) {
      if (disposed) return;
      pending = state;
      if (!retry) void drain();
    },
    dispose() {
      disposed = true;
      pending = null;
      if (retry) clearTimeout(retry);
      retry = null;
    },
  };
}
