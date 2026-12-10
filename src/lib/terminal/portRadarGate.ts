import { SERVER_URL_SCAN_MAX_BYTES } from "./commandBlocks";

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
 *  - or within `HINT_WINDOW_MS` of output that carries a loopback host pattern
 *    or explicit server hint, on the same backoff;
 *  - or, for a session that never sent an OSC 133 mark (no shell integration,
 *    or an agent session), at `UNINTEGRATED_MS` while PTY output is arriving,
 *    doubling up to `UNINTEGRATED_MAX_MS` while the pane sits quiet and
 *    resetting back to `UNINTEGRATED_MS` when new output arrives.
 *
 * The caller ticks as often as it likes; `due` says whether this tick probes.
 */

export const PROBE_BASE_MS = 3_000;
export const PROBE_MAX_MS = 30_000;
export const HINT_WINDOW_MS = 60_000;
export const UNINTEGRATED_MS = 30_000;
export const UNINTEGRATED_MAX_MS = 120_000;

export type RadarMark = "prompt_start" | "command_start" | "command_executed" | "command_finished";

const enc = new TextEncoder();
const LOOPBACK_HINT_NEEDLES: readonly Uint8Array[] = [
  enc.encode("localhost:"),
  enc.encode("127.0.0.1:"),
  enc.encode("0.0.0.0:"),
  enc.encode("[::1]:"),
  enc.encode("://localhost"),
  enc.encode("://127.0.0.1"),
  enc.encode("://0.0.0.0"),
  enc.encode("://[::1]"),
];
const EXPLICIT_SERVER_HINT_NEEDLES: readonly Uint8Array[] = [
  enc.encode("listening on "),
];

function containsAsciiLower(haystack: Uint8Array, needle: Uint8Array): boolean {
  const nLen = needle.length;
  const limit = haystack.length - nLen;
  if (limit < 0) return false;
  const first = needle[0];
  outer: for (let i = 0; i <= limit; i++) {
    let b = haystack[i];
    if (b >= 0x41 && b <= 0x5a) b += 0x20;
    if (b !== first) continue;
    for (let j = 1; j < nLen; j++) {
      let c = haystack[i + j];
      if (c >= 0x41 && c <= 0x5a) c += 0x20;
      if (c !== needle[j]) continue outer;
    }
    return true;
  }
  return false;
}

/**
 * Byte-level pre-check for `portGate.hint`: returns true only when an output
 * chunk contains a loopback host pattern (`localhost:`, `127.0.0.1:`,
 * `0.0.0.0:`, `[::1]:`, or `://` + loopback host) or an explicit server
 * listening banner (`listening on `). Non-loopback URLs such as `https://`
 * documentation or API links return false so they do not open a 60-second
 * fast-probing window.
 */
export function chunkHasServerHint(bytes: Uint8Array): boolean {
  if (bytes.length === 0 || bytes.length > SERVER_URL_SCAN_MAX_BYTES) return false;
  if (bytes.indexOf(0x3a) >= 0) {
    for (const needle of LOOPBACK_HINT_NEEDLES) {
      if (containsAsciiLower(bytes, needle)) return true;
    }
  }
  for (const needle of EXPLICIT_SERVER_HINT_NEEDLES) {
    if (containsAsciiLower(bytes, needle)) return true;
  }
  return false;
}

export interface PortRadarGate {
  /** An OSC 133 mark arrived. */
  mark(kind: RadarMark, now: number): void;
  /** Output that looks like a server announcing itself arrived. */
  hint(now: number): void;
  /** Live PTY output arrived; resets quiet backoff on unintegrated sessions. */
  output(now: number): void;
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
  let unintegratedDelay = UNINTEGRATED_MS;
  let lastOutputAt = -Infinity;
  let lastProbeAt = -Infinity;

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
    output(now) {
      lastOutputAt = now;
      unintegratedDelay = UNINTEGRATED_MS;
      if (!integrated && !active(now) && nextAt > now + UNINTEGRATED_MS) {
        nextAt = now + UNINTEGRATED_MS;
      }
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
        const hadOutput = lastOutputAt > lastProbeAt;
        if (hadOutput) {
          unintegratedDelay = UNINTEGRATED_MS;
          nextAt = now + unintegratedDelay;
        } else {
          nextAt = now + unintegratedDelay;
          unintegratedDelay = Math.min(unintegratedDelay * 2, UNINTEGRATED_MAX_MS);
        }
      }
      lastProbeAt = now;
    },
    reset() {
      integrated = false;
      running = false;
      hintUntil = 0;
      nextAt = 0;
      delay = PROBE_BASE_MS;
      unintegratedDelay = UNINTEGRATED_MS;
      lastOutputAt = -Infinity;
      lastProbeAt = -Infinity;
    },
  };
}
