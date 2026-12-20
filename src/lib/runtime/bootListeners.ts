// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lightweight coordination seam for boot-time Tauri event listeners.
 *
 * Kept separate from `idleShedderWiring.ts` so `src/main.ts` and
 * `src/App.svelte` can coordinate `cmd_main_ready` without pulling the
 * idle-shedder graph into the startup entry chunk.
 */
let bootListenersPromise: Promise<unknown> = Promise.resolve();

/**
 * Registers async Tauri event-listener promises installed by `main.ts` so
 * `App.svelte` waits for them before calling `cmd_main_ready`.
 */
export function registerBootListenersPromise(promise: Promise<unknown>): void {
  bootListenersPromise = promise;
}

/** Resolves once `main.ts` boot event listeners have finished attaching. */
export async function waitForBootListeners(): Promise<void> {
  await bootListenersPromise.catch(() => undefined);
}
