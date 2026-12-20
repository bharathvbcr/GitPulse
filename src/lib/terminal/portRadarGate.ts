// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * When the port radar (`cmd_terminal_listening_ports`, a full process-table
 * scan in the backend) is worth asking.
 *
 * It used to run every 3 s for every on-screen pane for as long as the pane
 * lived. A shell sitting at its prompt has no server to find, and its OSC 133
 * marks say so, so the gate allows a probe only while:
 *
 *  - a command is running (`command_executed` seen, no `command_finished` or
 *    new prompt since), at 3 s then doubling to 30 s while nothing is found;
 *  - or within `HINT_WINDOW_MS` of output that carries a `://`, which is how a
 *    server announces itself, on the same backoff;
 *  - or, for a session that never sent an OSC 133 mark (no shell integration,
 *    or an agent session), at the slow `UNINTEGRATED_MS` heartbeat, because
 *    there is no prompt to tell it is idle.
 *
 * The caller ticks as often as it likes; `due` says whether this tick probes.
 */

export const PROBE_BASE_MS = 3_000;
export const PROBE_MAX_MS = 30_000;
export const HINT_WINDOW_MS = 60_000;
export const UNINTEGRATED_MS = 30_000;

export type RadarMark = "prompt_start" | "command_start" | "command_executed" | "command_finished";

export interface PortRadarGate {
  /** An OSC 133 mark arrived. */
  mark(kind: RadarMark, now: number): void;
  /** Output that looks like a server announcing itself arrived. */
  hint(now: number): void;
  /** Whether a probe should run at `now`. */
  due(now: number): boolean;
  /** A probe ran at `now` and found nothing. */
  probed(now: number): void;
  /** Back to a session that has not been seen yet (the stream restarted). */
  reset(): void;
}

export function createPortRadarGate(): PortRadarGate {
  let integrated = false;
  let running = false;
  let hintUntil = 0;
  let nextAt = 0;
  let delay = PROBE_BASE_MS;

  const active = (now: number) => running || now < hintUntil;
  const sooner = (now: number) => {
    delay = PROBE_BASE_MS;
    if (nextAt === 0 || nextAt > now + PROBE_BASE_MS) nextAt = now + PROBE_BASE_MS;
  };

  return {
    mark(kind, now) {
      integrated = true;
      if (kind === "command_executed") {
        running = true;
        sooner(now);
      } else {
        running = false;
      }
    },
    hint(now) {
      // Link-heavy output must not keep resetting a grown backoff: only a
      // hint that opens a new window brings the next probe forward.
      const fresh = !active(now);
      hintUntil = now + HINT_WINDOW_MS;
      if (fresh) sooner(now);
    },
    due(now) {
      if (integrated && !active(now)) return false;
      return now >= nextAt;
    },
    probed(now) {
      if (active(now)) {
        nextAt = now + delay;
        delay = Math.min(delay * 2, PROBE_MAX_MS);
      } else {
        nextAt = now + UNINTEGRATED_MS;
      }
    },
    reset() {
      integrated = false;
      running = false;
      hintUntil = 0;
      nextAt = 0;
      delay = PROBE_BASE_MS;
    },
  };
}
