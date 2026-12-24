// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
import { describe, expect, it } from "vitest";
import { createFramesAhead, FRAMES_AHEAD, LONGEST_WAIT_MS, type FenceGl } from "./framesAhead";

/** A context that finishes frames only when told to. */
function fakeGl() {
  const state = { lost: false, finished: 0, made: 0, deleted: 0, flushed: 0 };
  const numbers = new Map<WebGLSync, number>();
  const gl: FenceGl = {
    SYNC_GPU_COMMANDS_COMPLETE: 0x9117, SYNC_STATUS: 0x9114, SIGNALED: 0x9119,
    fenceSync() {
      if (state.lost) return null;
      const sync: WebGLSync = {};
      numbers.set(sync, (state.made += 1));
      return sync;
    },
    getSyncParameter: (sync) => ((numbers.get(sync) ?? Infinity) <= state.finished ? 0x9119 : 0x9118),
    deleteSync() { state.deleted += 1; },
    flush() { state.flushed += 1; },
    isContextLost: () => state.lost,
  };
  return { gl, state };
}

describe("frames ahead of the graphics card", () => {
  it("holds the next frame back once too many are unfinished, and lets it go when one is done", () => {
    const { gl, state } = fakeGl();
    const ahead = createFramesAhead(gl);
    for (let i = 0; i < FRAMES_AHEAD; i += 1) {
      expect(ahead.full()).toBe(false);
      ahead.drawn();
    }
    expect(ahead.full()).toBe(true);
    state.finished = 1;
    expect(ahead.full()).toBe(false);
    expect(state.deleted).toBe(1);
  });

  it("never holds back a card that keeps up, and keeps no fences", () => {
    const { gl, state } = fakeGl();
    const ahead = createFramesAhead(gl);
    for (let i = 0; i < 100; i += 1) {
      ahead.drawn();
      state.finished = state.made - 1;
      expect(ahead.full()).toBe(false);
    }
    expect(state.deleted).toBe(99);
    expect(state.flushed).toBe(100);
  });

  it("does not wait forever for a browser that never says a frame is finished, and believes it again once it does", () => {
    const { gl, state } = fakeGl();
    let time = 0;
    const ahead = createFramesAhead(gl, () => time);
    for (let i = 0; i < FRAMES_AHEAD; i += 1) ahead.drawn();
    expect(ahead.full()).toBe(true);
    time = LONGEST_WAIT_MS - 1;
    expect(ahead.full()).toBe(true);
    time = LONGEST_WAIT_MS;
    expect(ahead.full()).toBe(false);
    // From here on it draws as it likes, and keeps one fence, not one for each frame.
    for (let i = 0; i < 100; i += 1) { ahead.drawn(); time += 16; expect(ahead.full()).toBe(false); }
    expect([state.made, state.deleted]).toEqual([FRAMES_AHEAD + 1, FRAMES_AHEAD]);
    state.finished = state.made;
    expect(ahead.full()).toBe(false);
    for (let i = 0; i < FRAMES_AHEAD; i += 1) ahead.drawn();
    expect(ahead.full()).toBe(true);
  });

  it("goes on waiting for a slow one as long as frames do finish", () => {
    const { gl, state } = fakeGl();
    let time = 0;
    const ahead = createFramesAhead(gl, () => time);
    for (let i = 0; i < FRAMES_AHEAD; i += 1) ahead.drawn();
    for (let i = 0; i < 10; i += 1) {
      expect(ahead.full()).toBe(true);
      time += LONGEST_WAIT_MS - 1;
      state.finished += 1;
      expect(ahead.full()).toBe(false);
      ahead.drawn();
    }
  });

  it("does not wait for a context that is gone", () => {
    const { gl, state } = fakeGl();
    const ahead = createFramesAhead(gl);
    for (let i = 0; i < FRAMES_AHEAD; i += 1) ahead.drawn();
    state.lost = true;
    expect(ahead.full()).toBe(false);
    for (let i = 0; i < 10; i += 1) ahead.drawn();
    expect(ahead.full()).toBe(false);
  });
});
