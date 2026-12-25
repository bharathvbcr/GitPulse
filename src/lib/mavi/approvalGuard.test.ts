// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { APPROVAL_ARM_MS, createApprovalGuard } from "./approvalGuard";

function guardAt() {
  let now = 1000;
  return { guard: createApprovalGuard(() => now), advance: (ms: number) => (now += ms) };
}

describe("createApprovalGuard", () => {
  it("admits nothing before the request has appeared", () => {
    const { guard, advance } = guardAt();
    advance(APPROVAL_ARM_MS * 10);
    expect(guard.admit()).toBe(false);
  });

  it("drops a press as the request appears and admits one after the wait", () => {
    const { guard, advance } = guardAt();
    guard.appeared();
    expect(guard.admit()).toBe(false);
    advance(APPROVAL_ARM_MS);
    expect(guard.admit()).toBe(true);
    expect(guard.admit()).toBe(true);
  });

  it("never lets a chord that is held down through", () => {
    const { guard, advance } = guardAt();
    guard.appeared();
    for (let i = 0; i < 50; i += 1) {
      advance(33);
      expect(guard.admit()).toBe(false);
    }
    advance(APPROVAL_ARM_MS);
    expect(guard.admit()).toBe(true);
  });

  it("drops a repeat that first comes after the wait, and a new press once it is over", () => {
    const { guard, advance } = guardAt();
    guard.appeared();
    // A system's delay before the first repeat is often 500 ms or more.
    advance(APPROVAL_ARM_MS + 100);
    expect(guard.admit(true)).toBe(false);
    expect(guard.admit()).toBe(false);
    advance(APPROVAL_ARM_MS);
    expect(guard.admit()).toBe(true);
  });

  it("waits again when the request comes back into view", () => {
    const { guard, advance } = guardAt();
    guard.appeared();
    advance(APPROVAL_ARM_MS);
    expect(guard.admit()).toBe(true);
    guard.appeared();
    expect(guard.admit()).toBe(false);
  });
});
