// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { normalizeRepoPath } from "../src/agents/paths";

function timeMs(fn: () => void): number {
  const start = performance.now();
  fn();
  return performance.now() - start;
}

describe("normalizeRepoPath slash handling", () => {
  it("collapses slash runs and trims trailing slashes", () => {
    expect(normalizeRepoPath("/a//b///c///")).toBe("/a/b/c");
    expect(normalizeRepoPath("a\\\\b//c/")).toBe("a/b/c");
    expect(normalizeRepoPath("//host//share///x//")).toBe("//host/share/x");
    expect(normalizeRepoPath("/")).toBeNull();
    expect(normalizeRepoPath("//")).toBeNull();
    expect(normalizeRepoPath("///")).toBeNull();
    expect(normalizeRepoPath("")).toBeNull();
  });

  it("stays linear on pathological slash runs (relative timing bound)", () => {
    const small = 20_000;
    const large = small * 8;
    const shapes = (n: number): string[] => [
      "/".repeat(n) + "x",
      "x" + "/".repeat(n),
      "a" + "/".repeat(n) + "b/",
      "//" + "/".repeat(n) + "x/",
      "\\".repeat(n) + "x",
    ];
    // Warm the JIT so the ratio measures the algorithm, not compilation.
    for (const s of shapes(1_000)) normalizeRepoPath(s);
    const tSmall = Math.max(
      0.05,
      timeMs(() => shapes(small).forEach((s) => normalizeRepoPath(s))),
    );
    const tLarge = timeMs(() => shapes(large).forEach((s) => normalizeRepoPath(s)));
    // 8x the input: linear is ~8x, quadratic is ~64x. Allow generous noise headroom.
    expect(tLarge / tSmall).toBeLessThan(30);
  });
});
