// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The WebGL2 side of the Rust terminal: uploads the instances Rust wrote and
 * draws them. The memory layout is `crates/waylode-term/core/DRAW.md`; nothing
 * here knows what a character, a style or a selection is.
 *
 * Three passes over the same instance buffer, each one draw call: cell
 * backgrounds, glyphs (a quad larger than the cell, so ink that leaves its cell
 * is kept), then underlines and strikes. A pass's quads collapse to nothing for
 * the cells it has nothing to draw in.
 */

import { createFramesAhead } from "./framesAhead";
import { CONTEXT_NEEDS } from "./protocol";

export const INSTANCE_BYTES = 16;
/** `slot_row` values sit in uniforms, four to a vector. */
export const MAX_SLOTS = 512;

export interface Metrics {
  cellW: number;
  cellH: number;
  slotW: number;
  slotH: number;
  padX: number;
  padY: number;
  atlasPx: number;
}

export type CursorShape = "bar" | "underline" | "hollow";

export interface Frame {
  cols: number;
  slots: number;
  /** `slots * cols * 16` bytes, a view on wasm memory. */
  instances: Uint8Array;
  /** Half-open slot ranges, flattened: `[from, to, from, to, ...]`. */
  dirty: Uint32Array;
  slotRow: Int32Array;
  offsetPx: number;
  cursor: { col: number; row: number; width: number; shape: CursorShape; rgba: number } | null;
  /** The scrollbar's thumb, in device pixels from the top. */
  thumb: { top: number; height: number; rgba: number } | null;
}

/** The scrollbar thumb's width and its gap to the edge, as parts of a cell height. */
const THUMB_WIDTH = 1 / 5;
const THUMB_GAP = 1 / 12;

const COMMON = `#version 300 es
precision highp float; precision highp int;
layout(location=0) in uvec4 cell; // glyph, fg, bg, deco
uniform ivec4 slotRow[${MAX_SLOTS / 4}];
uniform vec2 cellPx, view;
uniform float offsetPx;
uniform int cols;
vec2 corner() { return vec2(gl_VertexID & 1, gl_VertexID >> 1); }
vec4 rgba(uint c) { return vec4(c & 255u, (c >> 8) & 255u, (c >> 16) & 255u, c >> 24) / 255.0; }
bool origin(out vec2 at) {
  int slot = gl_InstanceID / cols, row = slotRow[slot >> 2][slot & 3];
  if (row < -1) return false;
  at = vec2(float(gl_InstanceID - slot * cols) * cellPx.x, float(row) * cellPx.y + offsetPx);
  return true;
}
vec4 place(vec2 px) { return vec4(px.x / view.x * 2.0 - 1.0, 1.0 - px.y / view.y * 2.0, 0.0, 1.0); }
const vec4 NOWHERE = vec4(2.0, 2.0, 0.0, 1.0);
`;

const BG_VS = `${COMMON}
flat out vec4 colour;
void main() {
  vec2 at;
  colour = rgba(cell.z); colour.rgb *= colour.a;
  gl_Position = colour.a > 0.0 && origin(at) ? place(at + corner() * cellPx) : NOWHERE;
}`;
const FLAT_FS = `#version 300 es
precision mediump float;
flat in vec4 colour; out vec4 o;
void main() { o = colour; }`;

const GLYPH_VS = `${COMMON}
uniform ivec2 slotPx, pad; uniform int perRow;
flat out vec4 colour; flat out int tint; out vec2 texel;
void main() {
  vec2 at; int slot = int(cell.x & 0xffffu);
  if (slot == 0 || !origin(at)) { gl_Position = NOWHERE; return; }
  bool wide = (cell.x & 0x20000u) != 0u;
  // A narrow glyph's ink box ends a pad past its own cell, not at the slot's edge.
  vec2 box = vec2(float(pad.x * 2) + cellPx.x * (wide ? 2.0 : 1.0), float(slotPx.y));
  vec2 c = corner() * box;
  texel = vec2(ivec2(slot % perRow, slot / perRow) * slotPx) + c;
  colour = rgba(cell.y);
  tint = (cell.x & 0x10000u) != 0u ? 0 : 1;
  gl_Position = place(at + c - vec2(pad));
}`;
const GLYPH_FS = `#version 300 es
precision mediump float; precision highp int;
uniform highp sampler2D mask, ink;
flat in vec4 colour; flat in int tint; in highp vec2 texel; out vec4 o;
void main() {
  // Whole texels to whole pixels: no filtering, so text is as sharp as it was rasterised.
  ivec2 t = ivec2(texel);
  if (tint == 1) { float a = texelFetch(mask, t, 0).r * colour.a; o = vec4(colour.rgb * a, a); }
  else o = texelFetch(ink, t, 0) * colour.a;
}`;

const DECO_VS = `${COMMON}
flat out uint kind; flat out vec4 colour, strike; out vec2 px;
void main() {
  vec2 at;
  kind = cell.w & 31u;
  if (kind == 0u || !origin(at)) { gl_Position = NOWHERE; return; }
  strike = rgba(cell.y);
  colour = vec4(rgba(cell.w >> 8).rgb, strike.a);
  px = corner() * cellPx + vec2(float(gl_InstanceID % cols) * cellPx.x, 0.0);
  gl_Position = place(at + corner() * cellPx);
}`;
const DECO_FS = `#version 300 es
precision highp float; precision highp int;
uniform vec2 cellPx; uniform float line, baseline;
flat in uint kind; flat in vec4 colour, strike; in vec2 px; out vec4 o;
bool band(float y, float top) { return y >= top && y < top + line; }
void main() {
  uint under = kind & 7u;
  // The underline sits below the baseline and always inside the cell.
  float top = min(baseline + line, cellPx.y - line);
  float two = min(top + 2.0 * line, cellPx.y - line), y = px.y, x = floor(px.x);
  float on = 0.0;
  if (under == 1u) on = band(y, top) ? 1.0 : 0.0;
  else if (under == 2u) on = band(y, two) || band(y, two - 2.0 * line) ? 1.0 : 0.0;
  else if (under == 3u) {
    float amp = max(line, 1.5), mid = cellPx.y - amp - line * 0.5;
    on = clamp(line * 0.5 + 0.5 - abs(y - mid - amp * sin(px.x * 6.2831853 / cellPx.x)), 0.0, 1.0);
  }
  else if (under == 4u) on = band(y, top) && mod(x, 2.0 * line) < line ? 1.0 : 0.0;
  else if (under == 5u) on = band(y, top) && mod(x, cellPx.x) < cellPx.x * 0.6 ? 1.0 : 0.0;
  vec4 c = vec4(colour.rgb, colour.a * on);
  if ((kind & 8u) != 0u && band(y, floor(cellPx.y * 0.5))) c = strike;
  if ((kind & 16u) != 0u && band(y, 0.0)) c = strike;
  if (c.a <= 0.0) discard;
  o = vec4(c.rgb * c.a, c.a);
}`;

const CURSOR_VS = `#version 300 es
precision highp float; precision highp int;
uniform vec4 box; uniform vec2 view; uniform vec4 fill;
flat out vec4 colour;
void main() {
  vec2 px = box.xy + vec2(gl_VertexID & 1, gl_VertexID >> 1) * box.zw;
  colour = vec4(fill.rgb * fill.a, fill.a);
  gl_Position = vec4(px.x / view.x * 2.0 - 1.0, 1.0 - px.y / view.y * 2.0, 0.0, 1.0);
}`;

interface Program {
  use(): void;
  at(name: string): WebGLUniformLocation | null;
}

/** The context is gone: the owner recreates the canvas or falls back. */
export class ContextLost extends Error {}

export interface GlRenderer {
  resize(widthPx: number, heightPx: number): void;
  /** New cell size or an emptied atlas: every slot is re-uploaded by the frame that follows. */
  setMetrics(metrics: Metrics, baselinePx: number): void;
  /** Coverage of one slot, `slotW * slotH` bytes. */
  uploadMask(slot: number, coverage: Uint8Array): void;
  /** A colour glyph (emoji), premultiplied RGBA of the same size. */
  uploadInk(slot: number, rgba: Uint8Array): void;
  draw(frame: Frame): void;
  /** Whether the frames before are still being drawn, so that another one would only wait. */
  behind(): boolean;
  /** The context is gone: stop asking for one that `restore` brings back. */
  forget(): void;
  isLost(): boolean;
  /** Bytes of GPU memory asked for: instances, atlas pages. */
  gpuBytes(): number;
  /** Gives the GPU memory back. `restore` asks for the context again; the canvas then fires `webglcontextrestored`. */
  dispose(): void;
  restore(): void;
}

export function createGlRenderer(canvas: OffscreenCanvas | HTMLCanvasElement): GlRenderer {
  const gl = canvas.getContext("webgl2", {
    // The pane may be translucent over the window's material.
    ...CONTEXT_NEEDS, alpha: true, premultipliedAlpha: true, antialias: false, depth: false, stencil: false,
    // A frame with nothing dirty draws nothing, so what was drawn must stay.
    preserveDrawingBuffer: true, powerPreference: "low-power",
  }) as WebGL2RenderingContext | null;
  if (!gl) throw new ContextLost("WebGL2 is not available");

  function compile(vs: string, fs: string): Program {
    const program = gl!.createProgram();
    for (const [kind, source] of [[gl!.VERTEX_SHADER, vs], [gl!.FRAGMENT_SHADER, fs]] as const) {
      const shader = gl!.createShader(kind);
      if (!shader) throw new ContextLost("WebGL context lost");
      gl!.shaderSource(shader, source);
      gl!.compileShader(shader);
      gl!.attachShader(program, shader);
      gl!.deleteShader(shader);
    }
    gl!.linkProgram(program);
    if (!gl!.getProgramParameter(program, gl!.LINK_STATUS)) {
      if (gl!.isContextLost()) throw new ContextLost("WebGL context lost");
      throw new Error(`terminal shader: ${gl!.getProgramInfoLog(program) ?? "link failed"}`);
    }
    const seen = new Map<string, WebGLUniformLocation | null>();
    return {
      use: () => gl!.useProgram(program),
      at(name) {
        let location = seen.get(name);
        if (location === undefined) { location = gl!.getUniformLocation(program, name); seen.set(name, location); }
        return location;
      },
    };
  }

  // Asked for while the context is alive: a lost one answers null.
  const lose = gl.getExtension("WEBGL_lose_context");
  const bg = compile(BG_VS, FLAT_FS);
  const glyph = compile(GLYPH_VS, GLYPH_FS);
  const deco = compile(DECO_VS, DECO_FS);
  const cursor = compile(CURSOR_VS, FLAT_FS);

  const vao = gl.createVertexArray();
  const instances = gl.createBuffer();
  gl.bindVertexArray(vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, instances);
  gl.enableVertexAttribArray(0);
  gl.vertexAttribIPointer(0, 4, gl.UNSIGNED_INT, INSTANCE_BYTES, 0);
  gl.vertexAttribDivisor(0, 1);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
  gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);

  let metrics: Metrics | null = null;
  let baseline = 0;
  let bufferBytes = 0;
  let mask: WebGLTexture | null = null;
  let ink: WebGLTexture | null = null;
  const rows = new Int32Array(MAX_SLOTS);
  let gone = false;
  const ahead = createFramesAhead(gl);

  function texture(unit: number, internal: number): WebGLTexture {
    const made = gl!.createTexture();
    gl!.activeTexture(gl!.TEXTURE0 + unit);
    gl!.bindTexture(gl!.TEXTURE_2D, made);
    gl!.texParameteri(gl!.TEXTURE_2D, gl!.TEXTURE_MIN_FILTER, gl!.NEAREST);
    gl!.texParameteri(gl!.TEXTURE_2D, gl!.TEXTURE_MAG_FILTER, gl!.NEAREST);
    gl!.texParameteri(gl!.TEXTURE_2D, gl!.TEXTURE_WRAP_S, gl!.CLAMP_TO_EDGE);
    gl!.texParameteri(gl!.TEXTURE_2D, gl!.TEXTURE_WRAP_T, gl!.CLAMP_TO_EDGE);
    gl!.texStorage2D(gl!.TEXTURE_2D, 1, internal, metrics!.atlasPx, metrics!.atlasPx);
    return made;
  }

  function slotOrigin(slot: number): [number, number] {
    const m = metrics!;
    const perRow = Math.floor(m.atlasPx / m.slotW);
    return [(slot % perRow) * m.slotW, Math.floor(slot / perRow) * m.slotH];
  }

  /** What all three cell passes share. */
  function setCells(program: Program, frame: Frame) {
    program.use();
    gl!.uniform4iv(program.at("slotRow"), rows, 0, Math.ceil(frame.slots / 4) * 4);
    gl!.uniform2f(program.at("cellPx"), metrics!.cellW, metrics!.cellH);
    gl!.uniform2f(program.at("view"), canvas.width, canvas.height);
    gl!.uniform1f(program.at("offsetPx"), frame.offsetPx);
    gl!.uniform1i(program.at("cols"), frame.cols);
  }

  function fill(rgba: number) {
    gl!.uniform4f(cursor.at("fill"), (rgba & 255) / 255, ((rgba >>> 8) & 255) / 255, ((rgba >>> 16) & 255) / 255, (rgba >>> 24) / 255);
  }

  function box(x: number, y: number, w: number, h: number) {
    gl!.uniform4f(cursor.at("box"), x, y, w, h);
    gl!.drawArrays(gl!.TRIANGLE_STRIP, 0, 4);
  }

  function drawBoxes(frame: Frame, line: number) {
    const { cellW, cellH } = metrics!;
    cursor.use();
    gl!.uniform2f(cursor.at("view"), canvas.width, canvas.height);
    if (frame.thumb) {
      const width = Math.round(cellH * THUMB_WIDTH);
      fill(frame.thumb.rgba);
      box(canvas.width - width - Math.round(cellH * THUMB_GAP), frame.thumb.top, width, frame.thumb.height);
    }
    const at = frame.cursor;
    if (!at) return;
    fill(at.rgba);
    const x = at.col * cellW;
    const y = at.row * cellH + frame.offsetPx;
    const w = cellW * at.width;
    if (at.shape === "bar") box(x, y, line, cellH);
    else if (at.shape === "underline") box(x, y + cellH - line, w, line);
    else {
      box(x, y, w, line);
      box(x, y + cellH - line, w, line);
      box(x, y + line, line, cellH - 2 * line);
      box(x + w - line, y + line, line, cellH - 2 * line);
    }
  }

  return {
    resize(width, height) {
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
    },
    setMetrics(next, baselinePx) {
      metrics = next;
      baseline = baselinePx;
      if (mask) gl.deleteTexture(mask);
      if (ink) gl.deleteTexture(ink);
      ink = null;
      mask = texture(0, gl.R8);
      bufferBytes = 0;
    },
    uploadMask(slot, coverage) {
      const m = metrics!;
      const [x, y] = slotOrigin(slot);
      gl.activeTexture(gl.TEXTURE0);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, x, y, m.slotW, m.slotH, gl.RED, gl.UNSIGNED_BYTE, coverage);
    },
    uploadInk(slot, rgba) {
      const m = metrics!;
      ink ??= texture(1, gl.RGBA8);
      const [x, y] = slotOrigin(slot);
      gl.activeTexture(gl.TEXTURE1);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, x, y, m.slotW, m.slotH, gl.RGBA, gl.UNSIGNED_BYTE, rgba);
    },
    draw(frame) {
      if (gone || gl.isContextLost()) return;
      const m = metrics;
      if (!m) return;
      if (frame.slots > MAX_SLOTS) throw new Error(`terminal frame has ${frame.slots} row slots, more than ${MAX_SLOTS}`);
      gl.viewport(0, 0, canvas.width, canvas.height);
      const rowBytes = frame.cols * INSTANCE_BYTES;
      const wanted = frame.slots * rowBytes;
      if (wanted !== bufferBytes) {
        gl.bufferData(gl.ARRAY_BUFFER, frame.instances, gl.DYNAMIC_DRAW, 0, wanted);
        bufferBytes = wanted;
      } else {
        for (let i = 0; i + 1 < frame.dirty.length; i += 2) {
          const from = frame.dirty[i] * rowBytes;
          gl.bufferSubData(gl.ARRAY_BUFFER, from, frame.instances, from, (frame.dirty[i + 1] - frame.dirty[i]) * rowBytes);
        }
      }
      rows.fill(-0x80000000);
      rows.set(frame.slotRow.subarray(0, frame.slots));
      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
      // Whole rows only: in a pane a part-cell taller, the slot below the screen would show as a strip while scrolled.
      const shown = Math.min(canvas.height, (frame.slots - 2) * m.cellH);
      gl.enable(gl.SCISSOR_TEST);
      gl.scissor(0, canvas.height - shown, canvas.width, shown);
      const count = frame.slots * frame.cols;
      const line = Math.max(1, Math.round(m.cellH / 18));

      setCells(bg, frame);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);

      setCells(glyph, frame);
      gl.uniform2i(glyph.at("slotPx"), m.slotW, m.slotH);
      gl.uniform2i(glyph.at("pad"), m.padX, m.padY);
      gl.uniform1i(glyph.at("perRow"), Math.floor(m.atlasPx / m.slotW));
      gl.uniform1i(glyph.at("mask"), 0);
      gl.uniform1i(glyph.at("ink"), ink ? 1 : 0);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);

      setCells(deco, frame);
      gl.uniform1f(deco.at("line"), line);
      gl.uniform1f(deco.at("baseline"), baseline);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, count);

      drawBoxes(frame, line);
      gl.disable(gl.SCISSOR_TEST);
      ahead.drawn();
    },
    behind: () => ahead.full(),
    gpuBytes() {
      const atlas = metrics ? metrics.atlasPx ** 2 : 0;
      return bufferBytes + (mask ? atlas : 0) + (ink ? atlas * 4 : 0);
    },
    forget() { gone = true; },
    isLost: () => gl.isContextLost(),
    dispose() { lose?.loseContext(); },
    restore() { lose?.restoreContext(); },
  };
}
