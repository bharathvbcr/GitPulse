// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { columnsOf, Engine, type EngineExports } from "./engine";

/** The module the app ships. */
async function shipped() {
  const { instance } = await WebAssembly.instantiate(readFileSync(path.join(import.meta.dirname, "waylode_term.wasm")), {});
  const engine = new Engine(instance.exports as unknown as EngineExports);
  return { engine, x: engine.x, memory: () => engine.x.memory.buffer.byteLength };
}
const bytes = (text: string) => new TextEncoder().encode(text);

describe("the shipped module", () => {
  it("does not multiply a link by the cells it is on", async () => {
    // 74 KB like this once gave a 138 MB answer and 2 GB of module memory, which every terminal shares.
    for (const length of [1000, 8000, 60_000]) {
      const { engine, x, memory } = await shipped();
      const pane = x.pane_open(120, 40, 5000);
      const holes = Array.from({ length: 40 * 60 }, (_, i) => `\x1b[${Math.floor(i / 60) + 1};${(i % 60) * 2 + 2}Hy`).join("");
      const uri = `https://e.example/${"a".repeat(length)}`;
      x.pane_feed(pane, engine.put(bytes(`\x1b]8;id=a;${uri}\x07${"x".repeat(4800)}\x1b]8;;\x07${holes}`)), 0);
      const { rows, more } = engine.rows(pane, 0, 40, false, true);
      expect(more).toBe(false);
      expect(rows.flatMap((row) => row.links).filter((link) => link.uri === uri)).toHaveLength(length < 8192 - 18 ? 2400 : 0);
      expect(x.out_len()).toBeLessThan(1 << 20);
      expect(engine.rows(pane, 0, 40, false, false).rows.every((row) => row.links.length === 0)).toBe(true);
      expect(engine.serialize(pane).length).toBeLessThan(10 << 20);
      expect(memory()).toBeLessThan(48 << 20);
    }
  });

  it("takes long work in short steps", async () => {
    const { engine, x } = await shipped();
    for (const unit of ["漢\x1b[99999b", `e${"\u0301".repeat(48)}\x1b[99999b`, "x\x1b[99999b", "\x1b#8"]) {
      const pane = x.pane_open(300, 100, 5000);
      const steps: number[] = [];
      const timed = (run: () => void) => { const began = performance.now(); run(); steps.push(performance.now() - began); };
      const output = bytes(unit.repeat(500));
      timed(() => x.pane_feed(pane, engine.put(output), 0));
      while (x.pane_busy(pane)) timed(() => x.pane_go_on(pane));
      x.pane_close(pane);
      steps.sort((a, b) => a - b);
      // The middle one, so that a busy machine does not decide. All at once it was seconds.
      expect(steps.length, unit).toBeGreaterThan(5);
      expect(steps[steps.length >> 1], unit).toBeLessThan(40);
    }
  });

  it("answers in parts when the rows asked for are too much for one", async () => {
    const { engine, x, memory } = await shipped();
    const pane = x.pane_open(500, 40, 9000);
    for (let i = 0; i < 9000; i += 100) x.pane_feed(pane, engine.put(bytes(Array.from({ length: 100 }, (_, n) => `${i + n} ${"漢".repeat(240)}\r\n`).join(""))), 0);
    const read: number[] = [];
    let parts = 0;
    for (let more = true; more; parts += 1) {
      const answer = engine.rows(pane, read.length, 9000, false, false);
      read.push(...answer.rows.map((row) => Number(row.text.split(" ")[0])));
      more = answer.more;
    }
    expect(parts).toBeGreaterThan(1);
    expect(read).toEqual(Array.from({ length: 9000 }, (_, i) => i));
    expect(memory()).toBeLessThan(64 << 20);
  });
});

describe("columnsOf", () => {
  it("is null for a row of single cells", () => {
    expect(columnsOf("plain", new Uint8Array())).toEqual({ columns: null, widths: null });
  });

  it("gives each UTF-16 unit the cell its character starts at, and that character's width", () => {
    // a, a wide character, a base with a combining mark, an astral wide character, b
    const text = "a終e\u0301🚀b";
    const cells = Uint8Array.of(1, 2, 1, 0, 2, 1);
    expect(columnsOf(text, cells)).toEqual({
      columns: [1, 2, 4, 4, 5, 5, 7],
      widths: [1, 2, 1, 1, 2, 2, 1],
    });
  });

  it("survives a row that starts with a mark, or lists too few widths", () => {
    expect(columnsOf("\u0301a", Uint8Array.of(0, 1))).toEqual({ columns: [1, 1], widths: [1, 1] });
    expect(columnsOf("ab", Uint8Array.of(1))).toEqual({ columns: [1, 2], widths: [1, 1] });
  });
});
