// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { createAnswerWatch, SLOW_STEPS, START_STEPS, STUCK_STEPS, WATCH_STEP_MS } from "./answerWatch";

function setup(started = true) {
  let now = 0;
  let timer: { run: () => void; at: number } | null = null;
  const state = { hidden: false };
  const ask = vi.fn(), stuck = vi.fn(), slow = vi.fn();
  const watch = createAnswerWatch({
    ask, stuck, slow, hidden: () => state.hidden, now: () => now,
    setTimer: (run, ms) => (timer = { run, at: now + ms }), clearTimer: () => { timer = null; },
  });
  if (started) watch.heard();
  /** Runs `count` checks, each `late` ms after it was due. */
  const checks = (count: number, late = 0) => {
    for (let i = 0; i < count && timer; i++) { const { run, at } = timer; timer = null; now = at + late; run(); }
  };
  return { watch, ask, stuck, slow, state, checks, idle: () => timer === null };
}

describe("the watch for a worker that stopped answering", () => {
  it("gives the worker up after a run of silent checks, once", () => {
    const t = setup();
    t.watch.used();
    t.checks(STUCK_STEPS - 1);
    expect(t.stuck).not.toHaveBeenCalled();
    t.checks(3);
    expect(t.stuck).toHaveBeenCalledExactlyOnceWith(STUCK_STEPS * WATCH_STEP_MS);
    expect(t.idle()).toBe(true);
  });
  it("asks one question at a time, and nothing while the worker is not used", () => {
    const t = setup();
    for (let i = 0; i < 50; i++) t.watch.used();
    expect(t.ask).toHaveBeenCalledTimes(1);
    t.watch.answered();
    expect(t.ask).toHaveBeenCalledTimes(1);
    // What was sent behind that question is asked about when the pause is over, then it rests.
    t.checks(1);
    expect(t.ask).toHaveBeenCalledTimes(2);
    t.watch.answered();
    t.checks(1);
    expect(t.idle()).toBe(true);
    expect(t.ask).toHaveBeenCalledTimes(2);
  });
  it("notices a worker that stops just after an answer, with nothing sent since", () => {
    const t = setup();
    t.watch.used();
    t.watch.answered();
    t.watch.used();
    t.checks(1 + STUCK_STEPS);
    expect(t.stuck).toHaveBeenCalledTimes(1);
  });
  it("takes any word as life, even with the answer still behind other work", () => {
    const t = setup();
    t.watch.used();
    for (let i = 0; i < 5; i++) { t.checks(STUCK_STEPS - 1); t.watch.heard(); }
    expect(t.stuck).not.toHaveBeenCalled();
    t.checks(STUCK_STEPS);
    expect(t.stuck).toHaveBeenCalledTimes(1);
  });
  it("does not count silence the page slept through, or a hidden window", () => {
    const t = setup();
    t.watch.used();
    t.checks(20, 60_000);
    t.state.hidden = true;
    t.checks(20);
    expect(t.stuck).not.toHaveBeenCalled();
    t.state.hidden = false;
    t.checks(STUCK_STEPS);
    expect(t.stuck).toHaveBeenCalledTimes(1);
  });
  it("is quiet once stopped", () => {
    const t = setup();
    t.watch.used();
    t.watch.stop();
    expect(t.idle()).toBe(true);
    expect(t.stuck).not.toHaveBeenCalled();
  });
  it("gives one that never said a word much less time, and warns of nothing", () => {
    const t = setup(false);
    t.watch.used();
    t.checks(START_STEPS - 1);
    expect(t.stuck).not.toHaveBeenCalled();
    t.checks(1);
    expect(t.stuck).toHaveBeenCalledExactlyOnceWith(START_STEPS * WATCH_STEP_MS);
    expect(t.slow).not.toHaveBeenCalled();
  });
  it("says after a few seconds that a started worker is silent, and takes it back when it speaks", () => {
    const t = setup();
    t.watch.used();
    t.checks(SLOW_STEPS - 1);
    expect(t.slow).not.toHaveBeenCalled();
    t.checks(4);
    expect(t.slow.mock.calls).toEqual([[true]]);
    t.watch.heard();
    expect(t.slow.mock.calls).toEqual([[true], [false]]);
    expect(t.stuck).not.toHaveBeenCalled();
  });
});
