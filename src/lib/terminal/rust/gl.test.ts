// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What each draw call would have read. What the shaders make of it is seen in a browser only (`harness/rust-terminal.html`). */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { FakeCanvas, FakeGl } from "./__tests__/fakes";
import { ContextLost, createGlRenderer, INSTANCE_BYTES, MAX_SLOTS, type Frame, type Metrics } from "./gl";

const METRICS: Metrics = { cellW: 10, cellH: 36, slotW: 30, slotH: 40, padX: 5, padY: 2, atlasPx: 100 };
const [COLS, SLOTS] = [4, 5];
/** Three rows on screen, one spare slot above and one below. */
function frame(part: Partial<Frame> = {}): Frame {
  return {
    cols: COLS, slots: SLOTS, instances: Uint8Array.from({ length: SLOTS * COLS * INSTANCE_BYTES }, (_, i) => i % 251), dirty: Uint32Array.of(0, SLOTS),
    slotRow: Int32Array.of(-1, 0, 1, 2, 3), offsetPx: -7, cursor: null, thumb: null, ...part,
  };
}
function setup(height = 3 * METRICS.cellH) {
  const canvas = new FakeCanvas(200, height);
  const renderer = createGlRenderer(canvas as unknown as OffscreenCanvas);
  renderer.setMetrics(METRICS, 28);
  return { canvas, renderer, gl: canvas.gl! };
}
const cells = (gl: FakeGl) => gl.draws.filter((one) => one.instanced);
/** `[x, y, width, height]` and colour of everything drawn over the cells. */
const boxes = (gl: FakeGl) => gl.draws.filter((one) => !one.instanced).map((one) => [one.uniforms.box, one.uniforms.fill]);

beforeEach(() => { FakeCanvas.webgl = "yes"; });

describe("starting", () => {
  it("says that WebGL2 is missing, or was lost meanwhile, apart from a shader that does not build", () => {
    FakeCanvas.webgl = "no";
    expect(() => setup()).toThrow(ContextLost);
    // One that the processor would draw is not taken either.
    const asked = vi.fn(() => null);
    expect(() => createGlRenderer({ getContext: asked } as unknown as OffscreenCanvas)).toThrow(ContextLost);
    expect(asked).toHaveBeenCalledWith("webgl2", expect.objectContaining({ failIfMajorPerformanceCaveat: true, preserveDrawingBuffer: true }));
    FakeCanvas.webgl = "yes";
    const lost = new FakeCanvas(1, 1);
    lost.getContext("webgl2");
    lost.gl!.lost = true;
    expect(() => createGlRenderer(lost as unknown as OffscreenCanvas)).toThrow(ContextLost);
    const broken = new FakeCanvas(1, 1);
    broken.getContext("webgl2");
    broken.gl!.linkError = "line 3: no such name";
    expect(() => createGlRenderer(broken as unknown as OffscreenCanvas)).toThrow(/^terminal shader: line 3: no such name$/);
  });
});

describe("a frame", () => {
  it("draws every cell three times over the same instances, each pass with where the rows are now", () => {
    const { gl, renderer } = setup();
    const drawn = frame();
    renderer.draw(drawn);
    expect(cells(gl).map((one) => one.count)).toEqual([20, 20, 20]);
    for (const { uniforms, instances } of cells(gl)) {
      expect(instances).toEqual(drawn.instances);
      expect(uniforms).toMatchObject({ cellPx: [10, 36], view: [200, 108], offsetPx: [-7], cols: [4] });
      const [slotRow, from, count] = uniforms.slotRow as [Int32Array, number, number];
      expect([...slotRow.subarray(0, 6)]).toEqual([-1, 0, 1, 2, 3, -0x80000000]);
      // Four to a vector: the last one is filled up with slots that hold nothing.
      expect([from, count]).toEqual([0, 8]);
    }
    const [, glyphs, lines] = cells(gl);
    expect(glyphs.uniforms).toMatchObject({ slotH: [40], pad: [5, 2], mask: [0], ink: [0], slotRects: [2] });
    expect(lines.uniforms).toMatchObject({ line: [2], baseline: [28] });
  });

  it("uploads all instances once, then only the rows that changed", () => {
    const { gl, renderer } = setup();
    renderer.draw(frame());
    const next = frame({ dirty: Uint32Array.of(1, 2, 3, 5) });
    next.instances.fill(9, 1 * 64, 2 * 64);
    next.instances.fill(8, 3 * 64, 5 * 64);
    renderer.draw(next);
    expect(gl.buffered).toEqual([{ whole: true, at: 0, bytes: 320 }, { whole: false, at: 64, bytes: 64 }, { whole: false, at: 192, bytes: 128 }]);
    expect(gl.draws.at(-1)!.instances).toEqual(next.instances);
    // Another grid needs another buffer.
    renderer.draw(frame({ cols: 2, instances: new Uint8Array(160) }));
    expect(gl.buffered.at(-1)).toEqual({ whole: true, at: 0, bytes: 160 });
  });

  it("shows whole rows only, in a pane that is taller by a part of one", () => {
    const { gl, renderer } = setup(130);
    renderer.draw(frame());
    expect(gl.draws[0].scissor).toEqual([0, 22, 200, 108]);
    expect(gl.viewport).toEqual([0, 0, 200, 130]);
    const small = setup(50);
    small.renderer.draw(frame());
    expect(small.gl.draws[0].scissor).toEqual([0, 0, 200, 50]);
  });

  it("refuses more rows than the shader has room for", () => {
    const { gl, renderer } = setup();
    expect(() => renderer.draw(frame({ slots: MAX_SLOTS + 1 }))).toThrow(/513 row slots/);
    expect(gl.draws).toEqual([]);
  });
});

describe("over the cells", () => {
  const red = [255 / 255, 0, 0, 128 / 255];
  const cursor = (shape: "bar" | "underline" | "hollow") => ({ col: 2, row: 1, width: 2, shape, rgba: 0x800000ff });
  // Column 2 of 10 px, row 1 of 36 px less the 7 the picture is shifted by.
  it.each([
    ["bar", [[20, 29, 2, 36]]],
    ["underline", [[20, 63, 20, 2]]],
    ["hollow", [[20, 29, 20, 2], [20, 63, 20, 2], [20, 31, 2, 32], [38, 31, 2, 32]]],
  ] as const)("the %s cursor is where its cell is while scrolling", (shape, expected) => {
    const { gl, renderer } = setup();
    renderer.draw(frame({ cursor: cursor(shape) }));
    expect(boxes(gl)).toEqual(expected.map((box) => [box, red]));
  });

  it("the scrollbar's thumb keeps to the right edge", () => {
    const { gl, renderer } = setup();
    renderer.draw(frame({ thumb: { top: 12, height: 40, rgba: 0x800000ff } }));
    expect(boxes(gl)).toEqual([[[200 - 7 - 3, 12, 7, 40], red]]);
  });
});

describe("the atlas", () => {
  it("puts each glyph in its slot, coverage and colour on pages of their own", () => {
    const { gl, renderer } = setup();
    renderer.uploadMask(4, Uint8Array.of(1));
    renderer.draw(frame());
    expect(gl.textures).toHaveLength(2);
    renderer.uploadInk(2, Uint8Array.of(2));
    renderer.uploadMask(5, Uint8Array.of(3));
    expect(gl.textures.map((one) => [one.format, one.size])).toEqual([["R8", 100], ["RG16UI", 256], ["RGBA8", 100]]);
    // Three slots of 30 by 40 to a line.
    expect(gl.textures[0].uploads).toMatchObject([{ x: 30, y: 40, w: 30, h: 40, bytes: Uint8Array.of(1) }, { x: 60, y: 40, bytes: Uint8Array.of(3) }]);
    expect(gl.textures[2].uploads).toMatchObject([{ x: 60, y: 0, w: 30, h: 40, bytes: Uint8Array.of(2) }]);
    renderer.draw(frame());
    expect(cells(gl).at(-2)!.uniforms.ink).toEqual([1]);
  });

  it("is given back and made anew for another cell size, with every instance uploaded again", () => {
    const { gl, renderer } = setup();
    renderer.uploadInk(0, new Uint8Array());
    renderer.draw(frame());
    renderer.setMetrics({ ...METRICS, atlasPx: 200 }, 28);
    expect(gl.textures.map((one) => [one.size, one.deleted])).toEqual([[100, true], [256, true], [100, true], [200, false], [256, false]]);
    renderer.draw(frame({ dirty: new Uint32Array() }));
    expect(gl.buffered.map((one) => one.whole)).toEqual([true, true]);
    expect(cells(gl).at(-2)!.uniforms.ink).toEqual([0]);
  });

  it("uploads variable-width rects into the atlas and records their origins in slotRects for GLYPH_VS", () => {
    const { gl, renderer } = setup();
    const rect3 = { x: 16, y: 40, w: 40, h: 40 };
    renderer.uploadMask(7, new Uint8Array(40 * 40).fill(9), rect3);
    renderer.draw(frame());
    const maskTex = gl.textures.find((one) => one.format === "R8" && !one.deleted)!;
    const rectTex = gl.textures.find((one) => one.format === "RG16UI" && !one.deleted);
    expect(rectTex).toBeDefined();
    expect(maskTex.uploads.at(-1)).toMatchObject({ x: 16, y: 40, w: 40, h: 40 });
    expect(rectTex!.uploads.at(-1)).toMatchObject({ x: 7, y: 0, w: 1, h: 1, bytes: Uint16Array.of(16, 40) });
    const glyphDraw = cells(gl).at(-2)!;
    expect(glyphDraw.uniforms).toMatchObject({ slotH: [40], pad: [5, 2], slotRects: [2] });
  });
});

describe("a lost context", () => {
  it("draws nothing, and none is drawn by the renderer it belonged to once it is back", async () => {
    const { canvas, gl, renderer } = setup();
    canvas.addEventListener("webglcontextlost", (event) => event.preventDefault());
    renderer.dispose();
    renderer.draw(frame());
    expect([gl.lost, gl.buffered]).toEqual([true, []]);
    await Promise.resolve();
    renderer.forget();
    expect(renderer.isLost()).toBe(true);
    renderer.restore();
    await Promise.resolve();
    expect([gl.lost, renderer.isLost()]).toEqual([false, false]);
    renderer.draw(frame());
    expect(gl.buffered).toEqual([]);
  });

  it("is not asked for where the browser cannot give one back", () => {
    FakeCanvas.webgl = "no extension";
    const { gl, renderer } = setup();
    renderer.dispose();
    renderer.restore();
    expect(gl.lost).toBe(false);
  });
});
