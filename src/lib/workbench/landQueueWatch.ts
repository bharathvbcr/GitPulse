// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Follows the merge train of one repository, from its events and from a question. */

import type { LandQueueStatusSnapshot, LandQueueTrainEvent } from "./attemptWorktree";

export interface LandQueueWatchDeps {
  listen: (handler: (event: LandQueueTrainEvent) => void) => Promise<() => void>;
  /** What the backend knows now. Rejects when it cannot say. */
  status: () => Promise<LandQueueStatusSnapshot>;
  show: (status: LandQueueStatusSnapshot) => void;
}

export interface LandQueueWatch {
  /** Asks again. A panel does this when it reloads. */
  refresh: () => Promise<void>;
  /** Nothing is shown after this, whatever is still on its way. */
  stop: () => void;
}

/**
 * Events carry the path the train was started from, and that can be another worktree
 * than the one on screen. So both are compared by `repo_key`, which only the answer to
 * the question tells: until it is there, events wait. An answer can also arrive after
 * an event that is newer; whichever of the two is later counts.
 */
export function watchLandQueue(deps: LandQueueWatchDeps): LandQueueWatch {
  let stopped = false;
  let unlisten: (() => void) | null = null;
  let shown: LandQueueStatusSnapshot | null = null;
  const waiting = new Map<string, LandQueueTrainEvent>();

  function show(next: LandQueueStatusSnapshot) {
    shown = next;
    deps.show(next);
  }

  function take(event: LandQueueTrainEvent) {
    if (stopped) return;
    if (shown === null) {
      waiting.set(event.repo_key, event);
      return;
    }
    if (event.repo_key !== shown.repo_key || event.timestamp_ms < shown.timestamp_ms) return;
    // Only the question answers with the mode.
    show({ ...event, post_land_restack_mode: shown.post_land_restack_mode });
  }

  async function refresh() {
    let answer: LandQueueStatusSnapshot;
    try {
      answer = await deps.status();
    } catch {
      // The panel works without a train; an older host has none to tell about.
      return;
    }
    if (stopped) return;
    const newer = shown !== null && shown.timestamp_ms > answer.timestamp_ms ? shown : answer;
    show({ ...newer, post_land_restack_mode: answer.post_land_restack_mode });
    const event = waiting.get(answer.repo_key);
    waiting.clear();
    // On a tie the answer stands: it also knows that a train has stopped without a word.
    if (event && event.timestamp_ms > answer.timestamp_ms) take(event);
  }

  deps
    .listen(take)
    .then((off) => {
      if (stopped) off();
      else unlisten = off;
    })
    .catch(() => {});
  void refresh();

  return {
    refresh,
    stop: () => {
      stopped = true;
      unlisten?.();
      unlisten = null;
    },
  };
}
