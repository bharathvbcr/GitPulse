// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { whenMainReady } from "./bootReady";
import { harnessStore } from "../stores/harnessStore";
import { refreshToolsStatus } from "../tools/onboardingStore";

let harnessProbed = false;
let toolsProbed = false;

/**
 * Triggers the one-per-session Manvi sidecar & local-model probe (`cmd_harness_status`
 * + `cmd_ai_status`). Called either on post-`cmd_main_ready` idle or on first user
 * interaction with the Manvi badge or commit box so cold startup never blocks on
 * loopback/sidecar probes.
 */
export function ensureHarnessProbed(
  refreshFn: () => Promise<unknown> = () => harnessStore.refresh(),
): boolean {
  if (harnessProbed) return false;
  harnessProbed = true;
  void refreshFn();
  return true;
}

/**
 * Triggers the one-per-session external tools status probe (`refreshToolsStatus`).
 * Gated behind post-`cmd_main_ready` idle or first user interaction with Settings /
 * SetupWizard so cold launch avoids spawning external tool checks before first paint.
 */
export function ensureToolsStatusProbed(
  refreshFn: () => Promise<unknown> = () => refreshToolsStatus(),
): boolean {
  if (toolsProbed) return false;
  toolsProbed = true;
  void refreshFn();
  return true;
}

interface IdleHost {
  requestIdleCallback?: (
    cb: () => void,
    options?: { timeout?: number },
  ) => number;
  cancelIdleCallback?: (id: number) => void;
}

/**
 * Schedules `callback` to run when the main thread is idle after `cmd_main_ready`
 * resolves, falling back to a zero-delay timer when `requestIdleCallback` is
 * unavailable. Returns a cancel handle for teardown.
 */
export function schedulePostReadyIdle(
  callback: () => void,
  host: IdleHost = globalThis as unknown as IdleHost,
): () => void {
  let cancelled = false;
  const run = () => {
    if (cancelled) return;
    callback();
  };
  if (typeof host.requestIdleCallback === "function") {
    const id = host.requestIdleCallback(run, { timeout: 1500 });
    return () => {
      cancelled = true;
      host.cancelIdleCallback?.(id);
    };
  }
  const timer = setTimeout(run, 0);
  return () => {
    cancelled = true;
    clearTimeout(timer);
  };
}

/**
 * Defers a non-critical startup task until `cmd_main_ready` has resolved
 * (`whenMainReady()`) and the main thread is idle (`schedulePostReadyIdle`).
 * Returns a cancel handle safe to call from Svelte `onMount`/`$effect` teardown.
 */
export function deferUntilMainReadyIdle(
  callback: () => void,
  deps: {
    whenReady?: () => Promise<void>;
    scheduleIdle?: (cb: () => void) => () => void;
  } = {},
): () => void {
  let disposed = false;
  let cancelIdle: (() => void) | null = null;
  const wait = deps.whenReady ?? whenMainReady;
  const schedule = deps.scheduleIdle ?? schedulePostReadyIdle;
  void wait().then(() => {
    if (disposed) return;
    cancelIdle = schedule(() => {
      if (disposed) return;
      callback();
    });
  });
  return () => {
    disposed = true;
    cancelIdle?.();
  };
}

/** Test seam: resets the once-per-session probe latches between test cases. */
export function resetPostReadyForTests(): void {
  harnessProbed = false;
  toolsProbed = false;
}
