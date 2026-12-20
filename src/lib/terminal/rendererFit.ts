// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { GpuState } from "./gpuRenderer";

/**
 * What a renderer change does to the grid.
 *
 * The WebGL renderer floors the device width of a character cell and the DOM
 * renderer does not, so the same box fits different column counts under each
 * (146 against 155 at one size, measured). A PTY resize is a SIGWINCH, and a
 * full-screen program answers it by repainting everything, so the grid is only
 * re-fitted for a renderer the pane will stay on:
 *
 *  - `webgl` is settled: fit to its metrics (a no-op when the grid already is).
 *  - `dom` is settled once nothing is about to replace it (the setting is off,
 *    the pane is hidden for good, or the context budget ran out): fit to the
 *    DOM's metrics, which are the ones it will keep.
 *  - `reset` (a lost context waiting out its recovery) and a `dom` that an
 *    attach follows (an idle shed) are transient: the grid keeps the size the
 *    WebGL metrics gave it, so the loss and the recovery are no resize at all.
 *  - A pane nobody is looking at (`attended` false: a hold that ran out, a slot
 *    eviction) is never re-fitted: the SIGWINCH would reach a program no one is
 *    watching, and `reveal` fits it to the renderer it shows with.
 */
export type RendererFitAction = "refit" | "hold";

export function fitActionForRendererChange(
  state: GpuState,
  previous: GpuState,
  transient: boolean,
  attended = true,
): RendererFitAction {
  if (state === previous) return "hold";
  if (!attended) return "hold";
  if (transient) return "hold";
  return "refit";
}
