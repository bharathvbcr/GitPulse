// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { countHidden, countWrapped, wrappedChildren } from "./wrappedChildren";

const at = (...tops: number[]) => tops.map((offsetTop) => ({ offsetTop }));

describe("countWrapped", () => {
  it("counts nothing for an empty strip or one that fits on its line", () => {
    expect(countWrapped([])).toBe(0);
    expect(countWrapped(at(3, 3, 3))).toBe(0);
  });

  it("counts every child that flowed below the first line", () => {
    expect(countWrapped(at(3, 3, 23, 23, 43))).toBe(3);
  });

  it("treats a rounding pixel as the same line", () => {
    expect(countWrapped(at(3, 4, 3))).toBe(0);
  });
});

describe("countHidden", () => {
  it("is the wrapped count while the first child fits", () => {
    expect(countHidden(at(3, 3, 23), false)).toBe(1);
    expect(countHidden(at(3, 3, 3), false)).toBe(0);
  });

  it("hides every child when even the first does not fit", () => {
    expect(countHidden(at(3, 23, 43), true)).toBe(3);
    expect(countHidden(at(3), true)).toBe(1);
  });

  it("counts nothing for an empty strip", () => {
    expect(countHidden([], true)).toBe(0);
  });
});

/**
 * A strip whose width depends on its own trim, as a flex item's does once the
 * "+N" chip it reports appears beside it: lifted, it lays out at `lifted`
 * wide; with a max-width it is flexed down to `trimmed` instead (WebKit gave
 * the compact Graph row 119.6px against the 140.3px it measured untrimmed).
 * Chips flow left to right, wrapping when one no longer fits, and the first
 * always stays on the first line.
 */
function strip(chipWidths: number[], gap: number, lifted: number, trimmed: number) {
  const node = { style: { maxWidth: "" }, parentElement: null, children: [] as unknown[] } as unknown as HTMLElement;
  const chips = chipWidths.map(() => ({}) as HTMLElement);
  (node as unknown as { children: unknown[] }).children = chips;
  const width = () => (node.style.maxWidth === "" ? lifted : Math.min(parseFloat(node.style.maxWidth), trimmed));
  const place = () => {
    let x = 0;
    let line = 0;
    return chipWidths.map((w, i) => {
      if (i > 0 && x + gap + w > width() + 0.01) {
        line += 1;
        x = 0;
      } else if (i > 0) x += gap;
      const left = x;
      x += w;
      return { left, right: left + w, top: line * 20 };
    });
  };
  node.getBoundingClientRect = () => ({ left: 0, right: width(), width: width() }) as DOMRect;
  chips.forEach((chip, i) => {
    chip.getBoundingClientRect = () => ({ left: place()[i].left, right: place()[i].right }) as DOMRect;
    Object.defineProperty(chip, "offsetTop", { get: () => place()[i].top });
  });
  return node;
}

describe("wrappedChildren", () => {
  it("counts against the width the trim leaves, not only the width before it", () => {
    // HEAD, main, origin/main, v1.2.3: HEAD + gap + main is 126.4px. Untrimmed
    // the strip is 140.3px (two on the line), but the trim it applies for
    // that leaves 119.6px, where main no longer fits.
    const node = strip([59.2, 59.2, 106.8, 90.4], 8, 140.3, 119.6);
    const counts: number[] = [];
    const action = wrappedChildren(node, { key: 0, onCount: (n) => counts.push(n) });
    expect(counts.at(-1)).toBe(3);
    expect(parseFloat(node.style.maxWidth)).toBeLessThanOrEqual(119.6);
    action.destroy();
  });

  it("keeps the count it measured when the trim holds", () => {
    const node = strip([59.2, 59.2, 106.8, 90.4], 8, 140.3, 140.3);
    const counts: number[] = [];
    const action = wrappedChildren(node, { key: 0, onCount: (n) => counts.push(n) });
    expect(counts.at(-1)).toBe(2);
    action.destroy();
  });
});
