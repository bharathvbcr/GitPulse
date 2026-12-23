// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The window's terminal workers: the first is started by the first Rust terminal and kept for the next. */
import type { FromWorker, ToWorker } from "./protocol";
import { createAnswerWatch } from "./answerWatch";
import type { TerminalPort } from "./rustTerminal";

/** What a webview must offer. Asked once; a "no" means every session gets xterm. */
let able: boolean | null = null;
function rustTerminalSupported(): boolean {
  able ??= typeof Worker === "function"
    && typeof OffscreenCanvas === "function"
    && typeof HTMLCanvasElement !== "undefined"
    && "transferControlToOffscreen" in HTMLCanvasElement.prototype
    && offscreenWebgl2();
  // A worker that could not start will not start for the next session either.
  return able && dead === null;
}

/** Why this window's terminals do not get the engine, or null when they do. */
export function rustTerminalRefusal(): string | null {
  if (rustTerminalSupported()) return null;
  return dead ?? "this system's web view cannot draw with WebGL from a worker";
}

function offscreenWebgl2(): boolean {
  try {
    const gl = new OffscreenCanvas(1, 1).getContext("webgl2");
    gl?.getExtension("WEBGL_lose_context")?.loseContext();
    return gl !== null;
  } catch {
    return false;
  }
}

/**
 * Terminals one worker draws. Each has a WebGL context of its own, and Chromium and WebKit let a worker
 * have four: a fifth takes the oldest one's away, whose terminal then stands still. A terminal keeps its
 * place until it is closed, also while it is hidden, so that no worker ever asks for a fifth.
 */
export const TERMINALS_PER_WORKER = 4;

/** Why no more terminals get the engine: a worker of this window failed. */
let dead: string | null = null;
const listeners = new Map<number, (message: FromWorker) => void>();
/** The worker each open terminal has its place in. */
const places = new Map<number, Crew>();
const crews = new Set<Crew>();

/** One worker and the terminals it draws. What ends it ends the engine for these, and for terminals opened later. */
class Crew {
  readonly ids = new Set<number>();
  private worker: Worker | null = null;
  private ended = false;
  private readonly watch = createAnswerWatch({
    ask: () => this.worker?.postMessage({ t: "ping", id: null } satisfies ToWorker),
    slow: (slow) => this.tell((id) => ({ t: "slow", id, slow })),
    stuck: (ms) => this.die(`it did not answer for ${Math.round(ms / 1000)} seconds`),
    hidden: () => document.hidden,
  });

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
    dead ??= reason;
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
  const crew = [...crews].find((one) => one.ids.size < TERMINALS_PER_WORKER) ?? new Crew();
  crews.add(crew);
  crew.ids.add(id);
  places.set(id, crew);
}

function leavePlace(id: number) {
  const crew = places.get(id);
  places.delete(id);
  crew?.ids.delete(id);
  // One is kept for the next terminal.
  if (crew?.ids.size === 0 && crews.size > 1) crew.end();
}

export const terminalPort: TerminalPort = {
  /** What is posted for a terminal that is closed, or never listened, goes nowhere. */
  post(message: ToWorker, transfer: Transferable[] = []) {
    if (message.id === null) return;
    places.get(message.id)?.post(message, transfer);
    // Its context is given back before the next terminal's `open` is read, which comes after this.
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
