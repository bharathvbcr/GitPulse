// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { measure } from "./FrameRate";

/** Paint a frame every `everyMs`, and none after `stopAfterMs`. */
function paint(everyMs: number, stopAfterMs = Infinity) {
  const start = Date.now();
  vi.stubGlobal("requestAnimationFrame", (callback: (stamp: number) => void) => {
    if (Date.now() - start + everyMs <= stopAfterMs) setTimeout(() => callback(Date.now() - start), everyMs);
    return 0;
  });
}

/** Run one 3 s phase, and say how long it took. */
async function phase() {
  const start = Date.now();
  let took = Number.NaN;
  const result = measure("width", 3000, null, null).then(value => { took = Date.now() - start; return value; });
  await vi.advanceTimersByTimeAsync(60_000);
  return { ...(await result), took };
}

describe("a frame-rate phase", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    vi.stubGlobal("document", { hidden: false, hasFocus: () => true, addEventListener() {}, removeEventListener() {} });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("ends with its window when frames arrive at a normal rate", async () => {
    paint(16);
    const result = await phase();
    expect(result.status).toBe("ok");
    expect(result.took).toBeLessThan(3100);
  });

  it("reports a low rate instead of failing the phase", async () => {
    // 29 usable intervals in 3 s, which is what a loaded macOS runner gave.
    paint(97);
    const result = await phase();
    expect(result).toMatchObject({ status: "ok", frames: 30, medianMs: 97 });
    expect(result.took).toBeLessThan(3300);
  });

  it("gives up at twice the window when frames are too rare to summarise", async () => {
    paint(500);
    const result = await phase();
    expect(result.status).toBe("too-few-frames");
    expect(result.took).toBeLessThan(7000);
  });

  it("does not count a frame that arrives after the limit", async () => {
    // 29 usable intervals by 3.1 s, then nothing until 8 s.
    const start = Date.now();
    vi.stubGlobal("requestAnimationFrame", (callback: (stamp: number) => void) => {
      const now = Date.now() - start;
      setTimeout(() => callback(Date.now() - start), now < 3200 ? 100 : 4900);
      return 0;
    });
    expect(await phase()).toMatchObject({ status: "too-few-frames", frames: 29 });
  });

  it.each([["from the start", 0], ["part-way", 1000]])("calls a page that is not painted %s stalled", async (_, stopAfterMs) => {
    paint(16, stopAfterMs);
    const result = await phase();
    expect(result.status).toBe("stalled");
    expect(result.took).toBe(9000);
  });
});
