// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Readiness barrier marking when the main window has finished its critical
 * startup path and signaled `cmd_main_ready`.
 *
 * Non-critical startup probes (such as `HarnessBadge`'s Manvi/AI loopback
 * sweep) await `whenMainReady()` so zero sidecar probes contend with initial
 * hydration or first paint.
 */

let ready = false;
let resolveReady: (() => void) | null = null;
let readyPromise: Promise<void> = new Promise<void>((resolve) => {
  resolveReady = resolve;
});

/** Resolves immediately if `cmd_main_ready` has already run, else waits for it. */
export function whenMainReady(): Promise<void> {
  return ready ? Promise.resolve() : readyPromise;
}

/** True once `cmd_main_ready` (or non-Tauri boot completion) has settled. */
export function isMainReady(): boolean {
  return ready;
}

/** Marks the main window ready and unblocks all deferred startup probes. */
export function markMainReady(): void {
  if (ready) return;
  ready = true;
  resolveReady?.();
  resolveReady = null;
}

/** Test seam: resets the readiness barrier between isolated test runs. */
export function resetMainReadyForTest(): void {
  ready = false;
  readyPromise = new Promise<void>((resolve) => {
    resolveReady = resolve;
  });
}
