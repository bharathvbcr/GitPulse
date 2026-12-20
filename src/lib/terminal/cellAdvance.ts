// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Terminal } from "@xterm/xterm";

/**
 * One cell width for every renderer.
 *
 * addon-webgl floors the font's advance to whole device pixels
 * (`floor(advance * dpr)`); the DOM renderer keeps the fraction. The two
 * therefore cut the same box into different columns (146 against 155 at font
 * 12, pixel ratio 2), and a change of renderer under an unchanged box changed
 * the grid, told the PTY, and had the program inside repaint its whole screen.
 *
 * The advance xterm hands both renderers is snapped here to what WebGL would
 * use, so the DOM renderer draws the cell the WebGL one does (its row
 * `letter-spacing` closes the sub-pixel gap, as the atlas's cell does for
 * WebGL) and neither costs the other a column. `letterSpacing` cannot do this
 * job: xterm rounds it to whole device pixels and applies it to both.
 *
 * The snap wraps the measure strategy's result, a private seam of xterm, so it
 * is checked and refuses quietly when xterm no longer has that shape: the grid
 * is then the stock one (renderers fitted separately), never a broken one.
 * The session reports that on its element (`data-cell-pin`), and the terminal
 * harness fails when it is not `on` or when a renderer swap changes a grid.
 *
 * The snap alone leaves one difference: the DOM renderer derives its CSS cell
 * from the whole canvas (`round(device cell * cols / dpr) / cols`), so at an odd
 * device cell width it depends on the column count held, while WebGL's is
 * `device cell / dpr` outright. `fitCell` is the cell a fit measures: the
 * device cell over the pixel ratio for both, which does not depend on the grid
 * held, so the same box gives the same grid under either renderer and the same
 * answer on every fit.
 *
 * The price, which is the point: the DOM renderer's grid now follows the pixel
 * ratio as WebGL's always did (a whole device cell over the ratio), so a window
 * moved between displays of different ratios refits a DOM-renderer terminal
 * once, where stock xterm kept its grid. One cell width for both renderers
 * and a ratio-independent DOM grid cannot both hold.
 *
 * The other price is the DOM renderer's cell, now the one WebGL always drew: up to
 * a pixel narrower than the font's advance (font 13 at ratio 1: 7.83 px to 7 px,
 * 10.6% tighter; font 16 at ratio 1: 9.64 to 9; at ratio 2 at most 5%). Glyphs are
 * not clipped, but the widest ones (W, M, m, @) touch in a run at ratio 1.
 * Measured by screenshot, 2026-11-30.
 */

interface MeasureResult { width: number; height: number }
interface MeasureStrategy { measure(): MeasureResult }
interface CharSizeService { measure(): void; _measureStrategy?: MeasureStrategy; width?: number }
interface CoreShape { _charSizeService?: CharSizeService; _coreBrowserService?: { dpr?: number } }

/** Added to the device-pixel count so `floor(snapped * dpr)` is that count again whatever the pixel ratio's float error. */
const GUARD = 1e-3;

/** The advance as addon-webgl will cut it: whole device pixels, expressed in CSS pixels. */
export function snapAdvance(width: number, dpr: number): number {
  if (!(width > 0) || !(dpr > 0)) return width;
  const device = Math.floor(width * dpr + 1e-9);
  return device >= 1 ? (device + GUARD) / dpr : width;
}

const pinned = new WeakSet<object>();

/**
 * Pins `term`'s measured advance to whole device pixels. Call once the terminal
 * is open (xterm builds its measuring service then). Returns whether the pin is
 * in place.
 */
export function pinCellAdvance(term: Terminal): boolean {
  const core = (term as unknown as { _core?: CoreShape })._core;
  const service = core?._charSizeService;
  const strategy = service?._measureStrategy;
  if (!service || !strategy || typeof strategy.measure !== "function" || typeof service.measure !== "function") return false;
  if (pinned.has(service)) return true;
  const measure = strategy.measure.bind(strategy);
  const dpr = () => {
    const ratio = core?._coreBrowserService?.dpr ?? globalThis.devicePixelRatio;
    return typeof ratio === "number" ? ratio : 1;
  };
  strategy.measure = () => {
    const result = measure();
    return { width: snapAdvance(result.width, dpr()), height: result.height };
  };
  pinned.add(service);
  service.measure();
  return true;
}

interface Size { width: number; height: number }
export interface CellDims {
  device?: { cell: Size; canvas?: Size };
  css: { cell: Size; canvas?: Size };
}

/** How far the pixel ratio the renderer's canvas implies may be from the live one: the DOM renderer rounds its CSS canvas to whole pixels. */
const DPR_TOLERANCE = 0.05;

/**
 * Whether the renderer's dimensions were cut at the live pixel ratio `dpr`.
 * A window that moves to another display changes `devicePixelRatio` at once,
 * while xterm re-measures a frame later; a fit in that gap would divide the
 * box by a device cell from the old display and propose a grid at about half
 * or double size. The ratio the canvas implies (device over CSS pixels) names
 * the one the dimensions belong to. Dimensions that carry no canvas cannot be
 * judged and count as current.
 */
export function dimensionsAreCurrent(dims: CellDims, dpr: number): boolean {
  const device = dims.device?.canvas;
  const css = dims.css.canvas;
  if (!device || !css || !(dpr > 0)) return true;
  // The larger side carries the smaller relative rounding error.
  const [d, c] = css.width >= css.height ? [device.width, css.width] : [device.height, css.height];
  if (!(d > 0) || !(c > 0)) return true;
  return Math.abs(d / c / dpr - 1) <= DPR_TOLERANCE;
}

/**
 * The cell a fit divides the box by: the device cell over the pixel ratio, the
 * same arithmetic for WebGL and for a pinned DOM renderer (whose device width
 * is the whole count plus the guard). A DOM renderer that was not pinned has a
 * fractional device width, and its own CSS cell is then the only honest one.
 */
export function fitCell(dims: CellDims, dpr: number): { width: number; height: number } {
  const css = dims.css.cell;
  const device = dims.device?.cell;
  if (!device || !(dpr > 0) || !(device.width > 0) || !(device.height > 0)) return { width: css.width, height: css.height };
  const whole = Math.floor(device.width);
  if (device.width - whole > 2 * GUARD) return { width: css.width, height: css.height };
  return { width: whole / dpr, height: device.height / dpr };
}
