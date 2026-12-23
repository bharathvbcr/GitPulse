// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * For `losingWorker.ts` only. Told `"lose contexts"`, the worker's WebGL contexts are lost, as when the
 * browser takes them away, and nothing ever gives them back: the app is not told more than that they are gone.
 */
const contexts = new Set<WebGL2RenderingContext>();
const getContext = OffscreenCanvas.prototype.getContext as (this: OffscreenCanvas, kind: string, options?: object) => unknown;
Object.defineProperty(OffscreenCanvas.prototype, "getContext", {
  value(this: OffscreenCanvas, kind: string, options?: object) {
    const made = getContext.call(this, kind, options);
    if (made instanceof WebGL2RenderingContext) contexts.add(made);
    return made;
  },
});
addEventListener("message", (event) => {
  if (event.data === "lose contexts") for (const one of contexts) if (!one.isContextLost()) one.getExtension("WEBGL_lose_context")?.loseContext();
});

export {};
