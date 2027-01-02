// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The app's terminal worker with the module the app ships, run in the test's own thread: only the canvas is a stand-in. */
import { readFileSync } from "node:fs";
import path from "node:path";
import { vi } from "vitest";
import type { EngineExports } from "../engine";
import type { FromWorker, ToWorker } from "../protocol";
import type { TerminalPort } from "../rustTerminal";
import { GlyphContext, type FakeGl } from "./fakes";

const MODULE = path.join(import.meta.dirname, "../waylode_term.wasm");
export const shippedModule = () => new Response(readFileSync(MODULE));

interface Options {
  /** Whether the page answers each beat with its next frame. */
  beats?: boolean;
  fetched?: () => Response | Promise<Response>;
  /** Exports to put in place of the module's own. */
  replaced?: (real: EngineExports) => Partial<EngineExports>;
}
const turn = () => new Promise<void>((resolve) => setImmediate(resolve));
/** Lets the worker go on until `ready`; not a wait in milliseconds, which a busy machine would decide. */
export async function until(ready: () => boolean) {
  for (let i = 0; i < 20_000; i += 1) { if (ready()) return; await turn(); }
  throw new Error("the worker never got there");
}

export async function startWorker({ beats = true, fetched = shippedModule, replaced }: Options = {}) {
  vi.resetModules();
  // Each glyph's first pixel says which character it is, for `screen`.
  GlyphContext.ink = (text) => [[255, 255, 255, text.codePointAt(0)! & 255]];
  const said: FromWorker[] = [];
  const listeners = new Map<number, (message: FromWorker) => void>();
  const ports: MessagePort[] = [];
  const Real = MessageChannel;
  // A real worker's timers end with it; these would go on into the next test.
  const timers: ReturnType<typeof setTimeout>[] = [];
  const { setTimeout: later } = globalThis;
  vi.stubGlobal("setTimeout", (run: () => void, ms?: number) => { const timer = later(run, ms); timers.push(timer); return timer; });
  let stopped = false;
  vi.stubGlobal("MessageChannel", class extends Real { constructor() { super(); ports.push(this.port1, this.port2); } });
  vi.stubGlobal("fetch", async () => fetched());
  if (replaced) {
    const { module, instance } = await WebAssembly.instantiate(readFileSync(MODULE), {});
    const real = instance.exports as unknown as EngineExports;
    vi.spyOn(WebAssembly, "instantiate").mockImplementation((async () => ({ module, instance: { exports: { ...real, ...replaced(real) } } })) as never);
  }
  const scope = globalThis as unknown as { onmessage: ((event: { data: ToWorker }) => void) | null };
  vi.stubGlobal("onmessage", null);
  /** As `postMessage`: what is handed over is gone here. A stand-in canvas cannot be cloned, and goes as it is. */
  const tell = (message: ToWorker, transfer: Transferable[] = []) => { if (!stopped) scope.onmessage?.({ data: message.t === "open" ? message : structuredClone(message, { transfer }) }); };
  vi.stubGlobal("postMessage", (message: FromWorker, transfer: Transferable[] = []) => {
    const data = structuredClone(message, { transfer });
    said.push(data);
    if (data.t === "beat" && beats) setImmediate(() => tell({ t: "beat", id: null }));
    if ("id" in data && data.id !== null) { const { id } = data; setImmediate(() => listeners.get(id)?.(data)); }
  });
  await import("../worker");
  const port: TerminalPort = {
    post: (message, transfer) => {
      const data = message.t === "open" ? message : structuredClone(message, { transfer });
      setImmediate(() => { if (!stopped) scope.onmessage?.({ data }); });
    },
    listen: (id, run) => { listeners.set(id, run); return () => { listeners.delete(id); }; },
  };
  return {
    said, tell, port,
    of: <T extends FromWorker["t"]>(t: T) => said.filter((m): m is Extract<FromWorker, { t: T }> => m.t === t),
    ready: () => until(() => said.some((m) => m.t === "ready")),
    stop: () => { stopped = true; for (const one of timers) clearTimeout(one); for (const one of ports) one.close(); },
  };
}
export type RunningWorker = Awaited<ReturnType<typeof startWorker>>;

/** The rows of text the last frame shows: what its instances name in the atlas, where its uniforms put them. */
export function screen(gl: FakeGl): string[] {
  const glyphs = gl.draws.filter((one) => one.instanced && "slotRects" in one.uniforms).at(-1);
  const atlas = gl.textures.find((one) => one.format === "R8" && !one.deleted);
  const rects = gl.textures.find((one) => one.format === "RG16UI" && !one.deleted);
  if (!glyphs || !atlas || !rects) return [];
  const { uniforms, instances } = glyphs;
  const [slotRow, [cols]] = [uniforms.slotRow[0] as Int32Array, uniforms.cols as number[]];
  const slotOrigins = new Map<number, [number, number]>();
  for (const upload of rects.uploads) {
    slotOrigins.set((upload.y << 8) | upload.x, [upload.bytes[0], upload.bytes[1]]);
  }
  const words = new Uint32Array(instances.slice().buffer);
  const rows: string[] = [];
  for (let slot = 0; slot < glyphs.count / cols; slot += 1) {
    const row = slotRow[slot];
    if (row < 0 || row >= glyphs.count / cols - 2) continue;
    let text = "";
    for (let col = 0; col < cols; col += 1) {
      const at = words[(slot * cols + col) * 4] & 0xffff;
      if (at === 0) { text += " "; continue; }
      const origin = slotOrigins.get(at);
      const code = origin && atlas.uploads.findLast((one) => one.x === origin[0] && one.y === origin[1])?.bytes[0];
      text += code === undefined ? "?" : String.fromCharCode(code);
    }
    rows[row] = text.trimEnd();
  }
  return rows;
}
