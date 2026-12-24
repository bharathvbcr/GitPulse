// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { createAdaptiveTimer, type AdaptiveHost } from "./adaptiveTimer";

function fakeHost() {
  return {
    setTimeout: vi.fn((_handler: () => void, _ms: number): unknown => 1),
    clearTimeout: vi.fn((_handle: unknown) => {}),
    addEventListener: vi.fn((_type: string, _listener: () => void) => {}),
    removeEventListener: vi.fn((_type: string, _listener: () => void) => {}),
    isHidden: () => false,
  } satisfies AdaptiveHost;
}

describe("a timer with no usable period", () => {
  it.each([0, -1, Number.NaN, Number.POSITIVE_INFINITY])("arms nothing for %s, and disposing is safe", (period) => {
    const host = fakeHost();
    const dispose = createAdaptiveTimer(() => {}, period, host);
    dispose();
    expect(host.setTimeout).not.toHaveBeenCalled();
  });

  it("while a usable period arms on the same host, and disposing cancels it", () => {
    const host = fakeHost();
    const dispose = createAdaptiveTimer(() => {}, 1000, host);
    expect(host.setTimeout).toHaveBeenCalledExactlyOnceWith(expect.any(Function), 1000);
    dispose();
    expect(host.clearTimeout).toHaveBeenCalledExactlyOnceWith(1);
  });
});
