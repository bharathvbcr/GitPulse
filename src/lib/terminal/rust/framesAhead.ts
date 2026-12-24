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
/**
 * How long a frame is waited for. A browser that never says that one is finished would leave the terminal
 * standing still, and nobody told, because the worker goes on answering. Four large terminals that the
 * processor draws can take six seconds.
 */
export const LONGEST_WAIT_MS = 10_000;

export type FenceGl = Pick<WebGL2RenderingContext,
  "fenceSync" | "getSyncParameter" | "deleteSync" | "flush" | "isContextLost" | "SYNC_GPU_COMMANDS_COMPLETE" | "SYNC_STATUS" | "SIGNALED">;

export function createFramesAhead(gl: FenceGl, now = () => performance.now()) {
  let fences: WebGLSync[] = [];
  /** Since when the next frame is held back. */
  let waiting: number | null = null;
  /** False once a wait was given up, until a frame does finish: nothing is held back meanwhile. */
  let believed = true;
  return {
    /** A frame was handed over. */
    drawn() {
      // One is enough to see whether they finish after all.
      if (!believed && fences.length > 0) return;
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
      while (fences.length > 0 && gl.getSyncParameter(fences[0], gl.SYNC_STATUS) === gl.SIGNALED) {
        gl.deleteSync(fences.shift()!);
        believed = true;
        waiting = null;
      }
      if (!believed || fences.length < FRAMES_AHEAD) { waiting = null; return false; }
      waiting ??= now();
      if (now() - waiting < LONGEST_WAIT_MS) return true;
      for (const fence of fences) gl.deleteSync(fence);
      fences = [];
      waiting = null;
      believed = false;
      return false;
    },
  };
}
