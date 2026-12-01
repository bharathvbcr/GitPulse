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
 * `TerminalSession.fit.test.ts` and the terminal harness fail when it does.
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
