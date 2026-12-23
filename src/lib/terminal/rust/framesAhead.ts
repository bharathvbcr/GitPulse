// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Frames given to WebGL that it has not finished. Nothing else holds the worker back: where the
 * processor does the graphics card's work, a frame can take longer than the next one is away. They
 * would queue up, and the first call that has to wait for them, such as closing the terminal, would
 * hold up every other terminal for that long.
 */

/** A graphics card is one or two frames behind. More means that it does not keep up. */
export const FRAMES_AHEAD = 3;

export type FenceGl = Pick<WebGL2RenderingContext,
  "fenceSync" | "getSyncParameter" | "deleteSync" | "flush" | "isContextLost" | "SYNC_GPU_COMMANDS_COMPLETE" | "SYNC_STATUS" | "SIGNALED">;

export function createFramesAhead(gl: FenceGl) {
  let fences: WebGLSync[] = [];
  return {
    /** A frame was handed over. */
    drawn() {
      const fence = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
      // None is made for a lost context.
      if (!fence) return;
      fences.push(fence);
      // An unflushed fence may never be passed.
      gl.flush();
    },
    /** Whether another frame would only wait behind the ones before it. */
    full(): boolean {
      // The fences of a lost context are never passed.
      if (gl.isContextLost()) fences = [];
      while (fences.length > 0 && gl.getSyncParameter(fences[0], gl.SYNC_STATUS) === gl.SIGNALED) gl.deleteSync(fences.shift()!);
      return fences.length >= FRAMES_AHEAD;
    },
  };
}
