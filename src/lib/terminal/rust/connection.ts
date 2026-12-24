// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The window's terminal workers: the first is started by the first Rust terminal and kept for the next. */
import { CONTEXT_NEEDS, type FromWorker, type ToWorker } from "./protocol";
import { createAnswerWatch } from "./answerWatch";
import type { TerminalPort } from "./rustTerminal";

const NO_WEBGL = "this system's web view cannot draw with WebGL from a worker";
const NO_CARD = "this system's web view draws without a graphics card, which is too slow for this engine";

/** Why this web view cannot run the engine, null when it can. Asked once; a reason means every session gets xterm. */
let unable: string | null | undefined;
function whyUnable(): string | null {
  if (typeof Worker !== "function" || typeof OffscreenCanvas !== "function" || typeof HTMLCanvasElement === "undefined"
    || !("transferControlToOffscreen" in HTMLCanvasElement.prototype)) return NO_WEBGL;
  if (offscreenWebgl2(CONTEXT_NEEDS)) return null;
  return offscreenWebgl2() ? NO_CARD : NO_WEBGL;
}

/** Why this window's terminals do not get the engine, or null when they do. */
export function rustTerminalRefusal(): string | null {
  if (unable === undefined) unable = whyUnable();
  // A worker that could not start will not start for the next session either.
  return dead ?? unable;
}

function offscreenWebgl2(needs?: WebGLContextAttributes): boolean {
  try {
    const gl = new OffscreenCanvas(1, 1).getContext("webgl2", needs);
    gl?.getExtension("WEBGL_lose_context")?.loseContext();
    return gl !== null;
  } catch {
    return false;
  }
}

/**
 * Terminals one worker draws in its whole life. Each has a WebGL context of its own, and Chromium and WebKit
 * let a worker have four: a fifth takes the oldest one's away, whose terminal then stands still. WebKit goes
 * on counting the context of a terminal that is closed, so a place is given once and never again. A worker
 * whose places are used up ends when its terminals are closed.
 */
export const TERMINALS_PER_WORKER = 4;
/** Workers that may fail, having worked, before the window stops starting new ones. */
export const FAILURES_ALLOWED = 3;

/** Why no more terminals get the engine in this window. */
let dead: string | null = null;
let failures = 0;
/** Whether any worker of this window ever ran: then a new one that does not start is one that failed, no more. */
let everRan = false;
const listeners = new Map<number, (message: FromWorker) => void>();
/** The worker each open terminal has its place in. */
const places = new Map<number, Crew>();
const crews = new Set<Crew>();

/** One worker and the terminals it draws. What ends it ends the engine for these; a terminal opened later gets another worker. */
class Crew {
  /** Its terminals that are open. One that hands its screen over is, until that is done. */
  readonly ids = new Set<number>();
  private given = 0;
  private worker: Worker | null = null;
  private ended = false;
  /** It worked, and has not answered for a while. The watch never says so of one that is still starting. */
  private silent = false;
  private readonly watch = createAnswerWatch({
    ask: () => this.worker?.postMessage({ t: "ping", id: null } satisfies ToWorker),
    slow: (slow) => { this.silent = slow; this.tell((id) => ({ t: "slow", id, slow })); },
    stuck: (ms) => this.die(`it did not answer for ${Math.round(ms / 1000)} seconds`),
    hidden: () => document.hidden,
  });

  get hasPlace() { return this.given < TERMINALS_PER_WORKER; }

  /** Whether the next terminal may have one. In a worker that does not answer it would stay blank, and not know why. */
  get takesMore() { return this.hasPlace && !this.silent; }

  take(id: number) {
    this.given += 1;
    this.ids.add(id);
  }

  leave(id: number) {
    this.ids.delete(id);
    // With places left it is kept for the next terminal, which then need not wait for it to start.
    if (this.ids.size === 0 && !this.hasPlace) this.end();
  }

  private tell(message: (id: number) => FromWorker) {
    for (const id of [...this.ids]) listeners.get(id)?.(message(id));
  }

  /** Stops the worker. What it already sent may still be on its way: a terminal is drawn by one engine only. */
  end() {
    this.ended = true;
    crews.delete(this);
    this.watch.stop();
    if (this.worker) this.worker.onmessage = this.worker.onerror = null;
    this.worker?.terminate();
    this.worker = null;
  }

  die(reason: string) {
    if (this.ended) return;
    failures += 1;
    // One that never ran will not in the next worker either: the module cannot be loaded here.
    if (!everRan || failures >= FAILURES_ALLOWED) dead ??= reason;
    this.end();
    this.tell((id) => ({ t: "failed", id, reason, alive: false }));
  }

  post(message: ToWorker, transfer: Transferable[]) {
    const to = this.connect();
    if (!to) return;
    to.postMessage(message, transfer);
    this.watch.used();
  }

  private connect(): Worker | null {
    if (this.worker || this.ended) return this.worker;
    let worker: Worker;
    try {
      worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module", name: "terminal" });
    } catch (error) {
      this.die(String(error));
      return null;
    }
    this.worker = worker;
    worker.onmessage = ({ data }: MessageEvent<FromWorker>) => {
      if (data.t !== "failed") everRan = true;
      if (data.t === "pong") { this.watch.answered(); return; }
      this.watch.heard();
      if (data.t === "ready") return;
      if (data.t === "beat") { requestAnimationFrame(() => this.worker?.postMessage({ t: "beat", id: null } satisfies ToWorker)); return; }
      if (data.t === "failed" && data.id === null) { this.die(data.reason); return; }
      if (data.id !== null) listeners.get(data.id)?.(data);
    };
    // An error the worker did not catch: its panes cannot be trusted to be drawn again.
    worker.onerror = (event) => this.die(event.message || "a terminal worker stopped");
    return worker;
  }
}

/** The reader does not want to wait for the worker of terminal `id`, which is not answering. */
export function giveUpRustEngine(id: number) { places.get(id)?.die("it was not answering, and you switched"); }

function takePlace(id: number) {
  const crew = [...crews].find((one) => one.takesMore) ?? new Crew();
  crews.add(crew);
  crew.take(id);
  places.set(id, crew);
}

function leavePlace(id: number) {
  places.get(id)?.leave(id);
  places.delete(id);
}

export const terminalPort: TerminalPort = {
  /** What is posted for a terminal that is closed, or never listened, goes nowhere. */
  post(message: ToWorker, transfer: Transferable[] = []) {
    if (message.id === null) return;
    places.get(message.id)?.post(message, transfer);
    if (message.t === "close") leavePlace(message.id);
  },
  listen(id, receive) {
    listeners.set(id, receive);
    if (dead === null) { if (!places.has(id)) takePlace(id); }
    // Told after `open` returns, as a failure that came later would be.
    else { const reason = dead; queueMicrotask(() => { if (listeners.get(id) === receive) receive({ t: "failed", id, reason, alive: false }); }); }
    return () => { listeners.delete(id); };
  },
};
