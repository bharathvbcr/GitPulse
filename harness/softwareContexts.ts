// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The app does not use the Rust engine where the browser would draw WebGL without a graphics card. Test
 * machines have none, and what the engine draws is tested there all the same: in the thread that loads
 * this, a context is given then too. Only for pages and workers here; the app has no such switch.
 */
const getContext = OffscreenCanvas.prototype.getContext as (this: OffscreenCanvas, kind: string, options?: object) => unknown;
Object.defineProperty(OffscreenCanvas.prototype, "getContext", {
  value(this: OffscreenCanvas, kind: string, options?: object) {
    return getContext.call(this, kind, options && { ...options, failIfMajorPerformanceCaveat: false });
  },
});

export {};
