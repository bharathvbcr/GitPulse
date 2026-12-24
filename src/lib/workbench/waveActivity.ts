// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Whether this window is running a wave, for callers that must not load the
 * wave itself to ask. A wave lives in the window that runs it: closing that
 * window's page down would leave the wave waiting for the person.
 */
let running: () => boolean = () => false;

/** Names the wave to ask about; the last one named is the only one. */
export function trackWave(check: () => boolean): void {
  running = check;
}

export function waveRunning(): boolean {
  return running();
}
