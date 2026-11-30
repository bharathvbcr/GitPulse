import { FitAddon } from "@xterm/addon-fit";
import type { IRenderDimensions, Terminal } from "@xterm/xterm";

/**
 * The grid a box holds, the same under either renderer.
 *
 * The two renderers cut a cell differently. The DOM renderer's cell is the
 * font's advance as measured; addon-webgl floors that to whole device pixels.
 * Fitting from `terminal.dimensions` therefore asked each renderer for its own
 * answer (4 of 5 font sizes differ at a pixel ratio of 2: 146 against 155
 * columns), so a change of renderer under an unchanged box changed the grid,
 * told the PTY, and made the program inside repaint the whole screen.
 *
 * The grid is fitted to the DOM renderer's cell under both. It is the wider
 * cell, so the grid always fits the box, and under WebGL the canvas is a little
 * narrower than the grid's box: a margin of unused background on the right, which is
 * the price of never fitting a terminal twice. The floor the other way would
 * overflow the DOM renderer's rows and clip its last columns.
 *
 * The addon's own arithmetic (padding, scrollbar, minimum grid) is kept: it is
 * handed a view of the terminal whose `dimensions` carry that cell.
 */

interface CharSizeSource {
  _core?: { _charSizeService?: { width?: number } };
}

/** The font's measured advance in CSS pixels, before any renderer rounds it; undefined when xterm does not expose it. */
export function measuredCharWidth(term: Terminal): number | undefined {
  const width = (term as unknown as CharSizeSource)._core?._charSizeService?.width;
  return typeof width === "number" && Number.isFinite(width) && width > 0 ? width : undefined;
}

/**
 * The renderer-independent cell, in CSS pixels, from what the renderer
 * reported: its height is already the same under both (whole device pixels), its
 * width is rebuilt from the measured advance. Without that advance the
 * renderer's own dimensions stand, which is what the addon would have used.
 */
export function uniformDimensions(
  reported: IRenderDimensions | undefined,
  charWidth: number | undefined,
  letterSpacing: number,
  dpr: number,
): IRenderDimensions | undefined {
  if (!reported || charWidth === undefined || !(dpr > 0)) return reported;
  const ratio = dpr;
  return {
    ...reported,
    css: {
      ...reported.css,
      cell: {
        width: charWidth + Math.round(letterSpacing) / ratio,
        height: reported.device.cell.height / ratio,
      },
    },
  };
}

export interface GridFit {
  /** The grid the terminal's box holds, or undefined while there is nothing to measure. */
  proposeDimensions(): { cols: number; rows: number } | undefined;
  /** Resizes the terminal to `proposeDimensions()`. */
  fit(): void;
}

export function createGridFit(term: Terminal): GridFit {
  const view = new Proxy(term, {
    get(target, key) {
      if (key === "dimensions") {
        return uniformDimensions(target.dimensions, measuredCharWidth(target), target.options.letterSpacing ?? 0, globalThis.devicePixelRatio || 1);
      }
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  const addon = new FitAddon();
  addon.activate(view);
  return {
    proposeDimensions: () => addon.proposeDimensions(),
    fit: () => addon.fit(),
  };
}
