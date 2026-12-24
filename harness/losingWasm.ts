// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Breaks the terminal engine for real, for `losingWorker.ts` only. `?loss=` says how:
 *  - `trap`: once told `"lose"`, the next frame calls the module with memory it does not have, and it traps;
 *  - `hang`: once told, the next frame never returns;
 *  - `mute`: loading the module never returns;
 *  - `refused`: the module may not be compiled.
 *
 * Told `"stall"`, whatever `loss` says, the worker is busy for eight seconds and then goes on.
 */
const how = new URL(location.href).searchParams.get("loss");
let told = false;
addEventListener("message", (event) => { if (event.data === "lose") told = true; });
addEventListener("message", (event) => { if (event.data === "stall") for (const end = performance.now() + 8_000; performance.now() < end;); });
const forever = () => { for (;;); };

type Export = (...args: number[]) => number;
const instantiate = WebAssembly.instantiate as (bytes: BufferSource, imports?: WebAssembly.Imports) => Promise<WebAssembly.WebAssemblyInstantiatedSource>;
Object.defineProperty(WebAssembly, "instantiate", {
  value: async (bytes: BufferSource, imports?: WebAssembly.Imports) => {
    if (how === "mute") forever();
    if (how === "refused") throw new WebAssembly.CompileError("refused by the policy");
    const { module, instance } = await instantiate(bytes, imports);
    const real = instance.exports as Record<string, WebAssembly.ExportValue>;
    const frame = real.pane_frame as Export;
    const pane_frame: Export = (pane, now) => {
      if (told && how === "hang") forever();
      // No terminal is at the end of memory: reading it is an access out of bounds.
      return frame(told && how === "trap" ? -64 : pane, now);
    };
    return { module, instance: { exports: { ...real, pane_frame } } };
  },
});
