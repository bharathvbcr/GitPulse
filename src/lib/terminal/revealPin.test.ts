// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createRevealPin, REVEAL_PIN_MS } from "./revealPin";

function pin() {
  let t = 1000;
  return { pin: createRevealPin(() => t), advance: (ms: number) => { t += ms; } };
}

describe("createRevealPin", () => {
  it("repins a scroll away from the tail soon after a show of a pane that was following", () => {
    const { pin: p, advance } = pin();
    p.arm(true);
    advance(50);
    expect(p.shouldRepin(true)).toBe(true);
  });

  it("does nothing when the view is still at the tail", () => {
    const { pin: p } = pin();
    p.arm(true);
    expect(p.shouldRepin(false)).toBe(false);
  });

  it("leaves a pane the reader had scrolled back alone", () => {
    const { pin: p } = pin();
    p.arm(false);
    expect(p.shouldRepin(true)).toBe(false);
  });

  it("stops once the window has passed", () => {
    const { pin: p, advance } = pin();
    p.arm(true);
    advance(REVEAL_PIN_MS);
    expect(p.shouldRepin(true)).toBe(false);
  });

  it("stops at the first gesture of the reader", () => {
    const { pin: p } = pin();
    p.arm(true);
    p.gesture();
    expect(p.shouldRepin(true)).toBe(false);
  });

  it("a later show arms it again, and a show of a scrolled-back pane disarms it", () => {
    const { pin: p, advance } = pin();
    p.arm(true);
    p.gesture();
    advance(5000);
    p.arm(true);
    expect(p.shouldRepin(true)).toBe(true);
    p.arm(false);
    expect(p.shouldRepin(true)).toBe(false);
  });

  it("a suspended pin repins nothing, and resuming it (the view did not move) restores the window", () => {
    const { pin: p, advance } = pin();
    p.arm(true);
    advance(100);
    const resume = p.suspend();
    expect(p.shouldRepin(true)).toBe(false);
    resume();
    expect(p.shouldRepin(true)).toBe(true);
    advance(REVEAL_PIN_MS);
    expect(p.shouldRepin(true)).toBe(false);
  });

  it("a gesture while suspended is final: resuming does not undo it", () => {
    const { pin: p } = pin();
    p.arm(true);
    const resume = p.suspend();
    p.gesture();
    resume();
    expect(p.shouldRepin(true)).toBe(false);
  });
});
