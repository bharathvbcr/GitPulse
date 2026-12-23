// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * For `losingWorker.ts` only. Told `"lose contexts"`, the worker's WebGL contexts are lost, as when the
 * browser takes them away, and nothing ever gives them back: the app is not told more than that they are gone.
 * Between `"no frame ends"` and `"frames end"` no fence is ever passed, as in a browser that does not say so.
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
let endless = false;
const getSyncParameter = WebGL2RenderingContext.prototype.getSyncParameter;
WebGL2RenderingContext.prototype.getSyncParameter = function (sync, name) {
  return endless && name === this.SYNC_STATUS ? this.UNSIGNALED : getSyncParameter.call(this, sync, name);
};
addEventListener("message", (event) => {
  if (event.data === "no frame ends" || event.data === "frames end") endless = event.data === "no frame ends";
  if (event.data === "lose contexts") for (const one of contexts) if (!one.isContextLost()) one.getExtension("WEBGL_lose_context")?.loseContext();
});

export {};
