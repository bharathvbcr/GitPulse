// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Shared visibility controller for persistently mounted global surfaces
 * (`TaskBoard`, `FleetView`, `AgentsView`) that remain mounted behind
 * `class:hidden` in `App.svelte`.
 *
 * Binds `() => active` once per surface and exposes:
 * - `derive(compute)` for `$derived.by(surface.derive(() => ...))`, so hidden
 *   surfaces read no store dependencies and hold their last value until shown.
 * - `createAdaptiveTimer(tick, baseMs, options)` for `$effect(...)`, so
 *   recurring UI timers stop completely while the surface is hidden and
 *   optionally catch up immediately when `active` transitions from false to true.
 *
 * Svelte 5 runes (`$derived.by`, `$effect`) remain directly at component scope
 * so Svelte's client compiler tracks reactivity accurately.
 */

import {
  browserAdaptiveHost,
  createAdaptiveTimer,
  type AdaptiveHost,
  type AdaptiveTimerOptions,
} from "./adaptiveTimer.ts";
import { recomputeWhileActive } from "./recomputeWhileActive.ts";

export interface SurfaceAdaptiveTimerOptions extends AdaptiveTimerOptions {
  /** Override the timer host (primarily for tests); defaults to `browserAdaptiveHost()`. */
  host?: AdaptiveHost | null;
  /**
   * Run `tick` once immediately when starting while active so relative
   * timestamps catch up without waiting for the next cadence interval.
   */
  immediate?: boolean;
}

export interface SurfaceActivity {
  /** Whether this persistent surface is currently visible/active. */
  isActive(): boolean;
  /**
   * Returns a getter for `$derived.by(surface.derive(() => ...))` that computes
   * on first read and while active, holding its last value while hidden.
   */
  derive<T>(compute: () => T): () => T;
  /**
   * Starts an adaptive timer only while this surface is active and returns a
   * cleanup callback for `$effect`. Reading `isActive()` synchronously ensures
   * Svelte tracks `active` and stops/restarts the timer across visibility flips.
   */
  createAdaptiveTimer(
    tick: () => void,
    baseMs: number,
    options?: SurfaceAdaptiveTimerOptions,
  ): () => void;
}

export function createSurfaceActivity(isActive: () => boolean): SurfaceActivity {
  return {
    isActive,
    derive<T>(compute: () => T): () => T {
      return recomputeWhileActive(isActive, compute);
    },
    createAdaptiveTimer(
      tick: () => void,
      baseMs: number,
      options: SurfaceAdaptiveTimerOptions = {},
    ): () => void {
      if (!isActive()) return () => {};
      const { host, immediate, ...timerOptions } = options;
      if (immediate) tick();
      const resolvedHost = host === undefined ? browserAdaptiveHost() : host;
      return createAdaptiveTimer(tick, baseMs, resolvedHost, {
        ...timerOptions,
        isActive,
      });
    },
  };
}
