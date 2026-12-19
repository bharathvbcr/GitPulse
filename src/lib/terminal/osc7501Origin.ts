// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Who an `OSC 7501` agent status came from, decided before the tab shows it
 * (spec 004 [T-41]). The status names the tab's agent only when a local agent
 * CLI holds the foreground; anything else in the tab (a shell that has
 * `ssh`ed to another host, `cat` of a file, a local script) can write the
 * same bytes, so its status is marked `local: false`.
 */

import type { AgentOscStatus } from "./commandBlocks";
import { isLocalLauncher } from "./copyActions";

export interface Osc7501OriginDeps {
  /**
   * The foreground program now: the context's `agent`, else its process
   * name. Bounded by the caller. A rejection or `null` is an unknown
   * foreground, which is not a local agent.
   */
  readForeground: () => Promise<string | null>;
  /** Shows a decided status, or `null` for a clear. */
  emit: (status: AgentOscStatus | null) => void;
  /** False once the tab is gone. */
  isLive: () => boolean;
}

export interface Osc7501Origin {
  /** A parsed status from the tab's output; `null` is a clear. */
  onStatus(status: AgentOscStatus | null): void;
}

/**
 * One foreground read in flight; statuses that arrive meanwhile replace the
 * waiting one and the newest is shown. A clear is shown at once and drops any
 * status still waiting, so a late read never brings a cleared status back.
 */
export function createOsc7501Origin(deps: Osc7501OriginDeps): Osc7501Origin {
  let waiting: AgentOscStatus | null = null;
  let reading = false;
  async function decide(): Promise<void> {
    reading = true;
    let foreground: string | null = null;
    try {
      foreground = await deps.readForeground();
    } catch {
      foreground = null;
    } finally {
      reading = false;
    }
    const status = waiting;
    waiting = null;
    if (status === null || !deps.isLive()) return;
    deps.emit({ ...status, local: isLocalLauncher(foreground) });
  }
  return {
    onStatus(status: AgentOscStatus | null): void {
      if (status === null) {
        waiting = null;
        deps.emit(null);
        return;
      }
      waiting = status;
      if (!reading) void decide();
    },
  };
}
