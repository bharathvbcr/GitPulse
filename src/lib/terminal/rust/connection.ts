// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The window's one terminal worker: started by the first Rust terminal, kept for the next. */
import type { FromWorker, ToWorker } from "./protocol";
import type { TerminalPort } from "./rustTerminal";

/** What a webview must offer. Asked once; a "no" means every session gets xterm. */
let able: boolean | null = null;
export function rustTerminalSupported(): boolean {
  able ??= typeof Worker === "function"
    && typeof OffscreenCanvas === "function"
    && typeof HTMLCanvasElement !== "undefined"
    && "transferControlToOffscreen" in HTMLCanvasElement.prototype
    && offscreenWebgl2();
  // A worker that could not start will not start for the next session either.
  return able && dead === null;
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

let worker: Worker | null = null;
let dead: string | null = null;
const listeners = new Map<number, (message: FromWorker) => void>();

function die(reason: string) {
  if (dead !== null) return;
  dead = reason;
  worker?.terminate();
  worker = null;
  for (const [id, receive] of [...listeners]) receive({ t: "failed", id, reason, alive: false });
}

function connect(): Worker | null {
  if (worker || dead !== null) return worker;
  try {
    worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module", name: "terminal" });
  } catch (error) {
    die(String(error));
    return null;
  }
  worker.onmessage = ({ data }: MessageEvent<FromWorker>) => {
    if (data.t === "ready") return;
    if (data.t === "beat") { requestAnimationFrame(() => worker?.postMessage({ t: "beat", id: null } satisfies ToWorker)); return; }
    if (data.t === "failed" && data.id === null) { die(data.reason); return; }
    if (data.id !== null) listeners.get(data.id)?.(data);
  };
  // An error the worker did not catch: its panes cannot be trusted to be drawn again.
  worker.onerror = (event) => die(event.message || "the terminal worker stopped");
  return worker;
}

export const terminalPort: TerminalPort = {
  post(message: ToWorker, transfer: Transferable[] = []) { connect()?.postMessage(message, transfer); },
  listen(id, receive) {
    listeners.set(id, receive);
    // Told after `open` returns, as a failure that came later would be.
    if (dead !== null) { const reason = dead; queueMicrotask(() => { if (listeners.get(id) === receive) receive({ t: "failed", id, reason, alive: false }); }); }
    return () => { listeners.delete(id); };
  },
};
