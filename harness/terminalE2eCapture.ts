// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * End-to-end measurement routines for the Rust terminal engine (`RustTerminal` +
 * real Web Worker + WASM VT parser + WebGL2 OffscreenCanvas renderer).
 *
 * Each round measures:
 *   - `control`: empty-page animation frame pacing (used by host-health gating).
 *   - `ttft`: time to first token from terminal open + worker startup to first painted prompt.
 *   - `echo_idle`: keydown-to-painted-frame echo latency on a quiet terminal.
 *   - `echo_streaming`: keydown-to-painted-frame echo latency while output streams (40 lines / 16 ms).
 *   - `reconnect_local`: local session reconnect time after worker termination/reset + replay.
 *
 * Journey order rotates on every round so no journey always runs first or last.
 */
import { RustTerminal, type TerminalPort } from "../src/lib/terminal/rust/rustTerminal";
import type { FromWorker, ToWorker } from "../src/lib/terminal/rust/protocol";
import { COLS, FILL_ROWS, ROWS, SCROLLBACK, STREAM_CHUNK, STREAM_INTERVAL_MS, line, rng } from "./scrollScript";

export type JourneyName = "ttft" | "echo_idle" | "echo_streaming" | "reconnect_local";

export const JOURNEY_ORDER: readonly JourneyName[] = [
  "ttft",
  "echo_idle",
  "echo_streaming",
  "reconnect_local",
];

export interface RoundCaptureRow {
  kind: "e2e_round";
  round: number;
  order: JourneyName[];
  control_frame_ms: number[];
  ttft_ms: number;
  echo_idle_ms: number[];
  echo_streaming_ms: number[];
  reconnect_local_ms: number;
  state: string;
}

const THEME = { background: "#141a29", foreground: "#e9edf8" };
const FONT = "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', monospace";

const nextFrame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve));

/**
 * Creates a standalone single-worker `TerminalPort` backed by the real terminal
 * worker (`worker.ts`). Using an isolated worker per journey/round prevents
 * shared-crew context exhaustion (`TERMINALS_PER_WORKER = 4`) and lets
 * `reconnect_local` terminate and respawn the real worker across 7+ rounds.
 */
function createIsolatedWorkerPort(): { port: TerminalPort; terminate: () => void } {
  const listeners = new Map<number, (message: FromWorker) => void>();
  let worker: Worker | null = null;
  let ended = false;

  function connect(): Worker | null {
    if (worker || ended) return worker;
    worker = new Worker(new URL("../src/lib/terminal/rust/worker.ts", import.meta.url), {
      type: "module",
      name: "terminal",
    });
    worker.onmessage = ({ data }: MessageEvent<FromWorker>) => {
      if (data.t === "ready" || data.t === "pong") return;
      if (data.t === "beat") {
        requestAnimationFrame(() => worker?.postMessage({ t: "beat", id: null } satisfies ToWorker));
        return;
      }
      if (data.id !== null) listeners.get(data.id)?.(data);
    };
    worker.onerror = (event) => {
      const reason = event.message || "terminal worker failed";
      for (const [id, fn] of listeners) fn({ t: "failed", id, reason, alive: false });
    };
    return worker;
  }

  return {
    port: {
      post(message: ToWorker, transfer: Transferable[] = []) {
        if (ended) return;
        connect()?.postMessage(message, transfer);
      },
      listen(id, receive) {
        listeners.set(id, receive);
        return () => { listeners.delete(id); };
      },
    },
    terminate() {
      ended = true;
      if (worker) {
        worker.onmessage = worker.onerror = null;
        worker.terminate();
        worker = null;
      }
      listeners.clear();
    },
  };
}

function makeTerminal(port: TerminalPort, scrollback = SCROLLBACK): RustTerminal {
  return new RustTerminal(
    port,
    {
      fontFamily: FONT,
      fontSize: 13,
      lineHeight: 1.15,
      scrollback,
      theme: THEME,
      macOptionIsMeta: false,
      smooth: true,
      mac: true,
      openLink: () => {},
      hoverLink: () => {},
    },
    { cols: COLS, rows: ROWS },
  );
}

/** Measure empty-page animation frame intervals for host-health pacing checks. */
export async function measureControlFrames(frames = 60): Promise<number[]> {
  const frameMs: number[] = [];
  let last = await nextFrame();
  for (let i = 0; i < frames; i += 1) {
    const at = await nextFrame();
    frameMs.push(Math.round((at - last) * 1000) / 1000);
    last = at;
  }
  return frameMs;
}

/**
 * Journey 1: Time to first token (TTFT) after terminal open.
 * Starts timing before worker/terminal open, writes an initial shell prompt token,
 * and stops at the first `onRender` callback after the token has been parsed.
 */
export async function measureTtft(host: HTMLElement): Promise<number> {
  host.replaceChildren();
  const iso = createIsolatedWorkerPort();
  const term = makeTerminal(iso.port);
  let failure = "";
  term.onFailure((reason) => { failure = reason; });
  try {
    let parsed = false;
    let resolvePaint: (at: number) => void = () => {};
    const painted = new Promise<number>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("TTFT timed out after 10 s")), 10_000);
      resolvePaint = (at) => {
        clearTimeout(timer);
        resolve(at);
      };
    });
    term.onRender(() => {
      if (parsed) resolvePaint(performance.now());
    });
    const started = performance.now();
    term.open(host);
    term.write("\x1b[32mwaylode\x1b[0m $ ", () => {
      parsed = true;
    });
    const done = await painted;
    if (failure) throw new Error(`TTFT failed: ${failure}`);
    return Math.round((done - started) * 1000) / 1000;
  } finally {
    term.dispose();
    iso.terminate();
    host.replaceChildren();
  }
}

/**
 * Journey 2: Key-to-screen echo latency under idle or streaming output load.
 * Dispatches synthetic keydown events into `RustTerminal`'s textarea, echoes each
 * key back via `term.write`, and times until the first painted frame after echo.
 */
export async function measureEcho(
  host: HTMLElement,
  stream: boolean,
  round: number,
  streamLines = 40,
  keys = 15,
): Promise<number[]> {
  host.replaceChildren();
  const iso = createIsolatedWorkerPort();
  const term = makeTerminal(iso.port);
  let failure = "";
  term.onFailure((reason) => { failure = reason; });
  let streamTimer: ReturnType<typeof setInterval> | undefined;
  try {
    term.open(host);
    // Warm up scrollback with realistic content.
    const next = rng(17 + round);
    const seedLines = Array.from({ length: 120 }, (_, i) => line(next, i)).join("\r\n") + "\r\n";
    await new Promise<void>((resolve) => term.write(seedLines, resolve));
    if (failure) throw new Error(`echo (${stream ? "streaming" : "idle"}) failed: ${failure}`);

    term.textarea.focus();
    let echoed = false;
    let drawn: (at: number) => void = () => {};
    term.onRender(() => {
      if (echoed) drawn(performance.now());
    });
    term.onData((text) => {
      term.write(text, () => { echoed = true; });
    });

    if (stream) {
      let count = 0;
      const streamRng = rng(29 + round);
      streamTimer = setInterval(() => {
        term.write(STREAM_CHUNK(streamRng, FILL_ROWS + count, streamLines));
        count += streamLines;
      }, STREAM_INTERVAL_MS);
    }

    const pause = rng(31 + round);
    const delays: number[] = [];
    for (let i = 0; i < keys; i += 1) {
      await new Promise((resolve) => setTimeout(resolve, 40 + pause() * 35));
      const key = String.fromCharCode(97 + (i % 26));
      const event = new KeyboardEvent("keydown", {
        key,
        code: `Key${key.toUpperCase()}`,
        bubbles: true,
        cancelable: true,
      });
      Object.defineProperty(event, "keyCode", { value: 65 + (i % 26) });
      echoed = false;
      const began = performance.now();
      const painted = new Promise<number>((resolve, reject) => {
        const late = setTimeout(
          () => reject(new Error(`echo key ${i} timed out after 5 s (${stream ? "streaming" : "idle"})`)),
          5_000,
        );
        drawn = (when) => {
          clearTimeout(late);
          drawn = () => {};
          resolve(when);
        };
      });
      term.textarea.dispatchEvent(event);
      delays.push(Math.round(((await painted) - began) * 1000) / 1000);
    }
    if (failure) throw new Error(`echo (${stream ? "streaming" : "idle"}) failed: ${failure}`);
    return delays;
  } finally {
    if (streamTimer !== undefined) clearInterval(streamTimer);
    term.dispose();
    iso.terminate();
    host.replaceChildren();
  }
}

/**
 * Journey 3: Local session reconnect time after worker reset.
 * Starts an active terminal session with buffered local scrollback, forcibly
 * terminates its worker to simulate a worker reset, then times spawning a new
 * worker + mounting a replacement `RustTerminal` + replaying the local session
 * buffer + painting the live reattached prompt.
 */
export async function measureLocalReconnect(host: HTMLElement, round: number): Promise<number> {
  host.replaceChildren();
  const initialIso = createIsolatedWorkerPort();
  const initialTerm = makeTerminal(initialIso.port);
  let initialFailure = "";
  initialTerm.onFailure((reason) => { initialFailure = reason; });

  const replayRng = rng(53 + round);
  const replayPayload =
    Array.from({ length: 200 }, (_, i) => line(replayRng, i)).join("\r\n") + "\r\n\x1b[36mreconnected\x1b[0m $ ";

  let reattachedIso: ReturnType<typeof createIsolatedWorkerPort> | null = null;
  let reattachedTerm: RustTerminal | null = null;
  try {
    initialTerm.open(host);
    await new Promise<void>((resolve) => initialTerm.write(replayPayload, resolve));
    if (initialFailure) throw new Error(`reconnect setup failed: ${initialFailure}`);

    // Begin reconnect timing at the moment of worker reset.
    const started = performance.now();
    initialTerm.dispose();
    initialIso.terminate();
    host.replaceChildren();

    reattachedIso = createIsolatedWorkerPort();
    reattachedTerm = makeTerminal(reattachedIso.port);
    let reconnectFailure = "";
    reattachedTerm.onFailure((reason) => { reconnectFailure = reason; });

    let replayed = false;
    let resolvePaint: (at: number) => void = () => {};
    const painted = new Promise<number>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("local reconnect timed out after 10 s")), 10_000);
      resolvePaint = (at) => {
        clearTimeout(timer);
        resolve(at);
      };
    });
    reattachedTerm.onRender(() => {
      if (replayed) resolvePaint(performance.now());
    });

    reattachedTerm.open(host);
    reattachedTerm.write(replayPayload, () => {
      replayed = true;
    });

    const done = await painted;
    if (reconnectFailure) throw new Error(`reconnect failed: ${reconnectFailure}`);
    return Math.round((done - started) * 1000) / 1000;
  } finally {
    initialTerm.dispose();
    initialIso.terminate();
    reattachedTerm?.dispose();
    reattachedIso?.terminate();
    host.replaceChildren();
  }
}

/** Rotated journey order for a given round index. */
export function journeyOrderForRound(round: number): JourneyName[] {
  const offset = round % JOURNEY_ORDER.length;
  return [...JOURNEY_ORDER.slice(offset), ...JOURNEY_ORDER.slice(0, offset)];
}

/** Runs `rounds` interleaved end-to-end rounds and returns per-round telemetry rows. */
export async function runCaptureRounds(
  host: HTMLElement,
  rounds: number,
  options: { keys?: number; streamLines?: number; controlFrames?: number } = {},
): Promise<RoundCaptureRow[]> {
  const keys = options.keys ?? 15;
  const streamLines = options.streamLines ?? 40;
  const controlFrames = options.controlFrames ?? 60;
  const rows: RoundCaptureRow[] = [];

  for (let round = 0; round < rounds; round += 1) {
    const control_frame_ms = await measureControlFrames(controlFrames);
    const order = journeyOrderForRound(round);
    let ttft_ms = 0;
    let echo_idle_ms: number[] = [];
    let echo_streaming_ms: number[] = [];
    let reconnect_local_ms = 0;

    for (const journey of order) {
      if (journey === "ttft") {
        ttft_ms = await measureTtft(host);
      } else if (journey === "echo_idle") {
        echo_idle_ms = await measureEcho(host, false, round, streamLines, keys);
      } else if (journey === "echo_streaming") {
        echo_streaming_ms = await measureEcho(host, true, round, streamLines, keys);
      } else if (journey === "reconnect_local") {
        reconnect_local_ms = await measureLocalReconnect(host, round);
      }
      await new Promise((resolve) => setTimeout(resolve, 40));
    }

    rows.push({
      kind: "e2e_round",
      round,
      order,
      control_frame_ms,
      ttft_ms,
      echo_idle_ms,
      echo_streaming_ms,
      reconnect_local_ms,
      state: "rust",
    });
  }

  return rows;
}
