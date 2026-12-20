// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  placeTooltipBubble,
  preferredTipSide,
  tipCoversAnchor,
  type TipRect,
  type TipSide,
} from "./tipPlace";

const VIEW = { width: 1200, height: 800 };
const BUBBLE = { width: 180, height: 28 };

function anchor(top: number, left = 400, width = 28, height = 24): TipRect {
  return { left, top, width, height };
}

describe("preferredTipSide", () => {
  it("reads above and beside, and treats anything else as below", () => {
    for (const value of [null, undefined, "", "  ", "below", "ABOVE", "BESIDE", "left", "above ", " beside"]) {
      const trimmed = value?.trim();
      expect(preferredTipSide(value)).toBe(trimmed === "above" || trimmed === "beside" ? trimmed : "below");
    }
    expect(preferredTipSide("above")).toBe("above");
    expect(preferredTipSide("  above  ")).toBe("above");
    expect(preferredTipSide("beside")).toBe("beside");
  });
});

describe("placeTooltipBubble", () => {
  it("opens below a mid-pane control and clears the anchor", () => {
    const box = anchor(300);
    const placed = placeTooltipBubble(box, BUBBLE, VIEW);
    expect(placed.side).toBe("below");
    expect(placed.top).toBe(box.top + box.height + 8);
    expect(tipCoversAnchor(placed, box, BUBBLE)).toBe(false);
  });

  it("opens above a toolbar control that asks for it, clear of the anchor", () => {
    // The whitespace toggle sits on the code toolbar. Below, the bubble
    // landed on the first source line.
    const box = anchor(48, 640);
    const placed = placeTooltipBubble(box, BUBBLE, VIEW, "above");
    expect(placed.side).toBe("above");
    expect(placed.top).toBe(box.top - BUBBLE.height - 8);
    expect(tipCoversAnchor(placed, box, BUBBLE)).toBe(false);
    expect(placed.top).toBeGreaterThanOrEqual(8);
  });

  it("stays in the toolbar band when a top-edge control cannot open above", () => {
    // The whitespace toggle in a window with no chrome above it. Opening
    // below lands on the first source line.
    const box = anchor(6, 200, 26, 27);
    const placed = placeTooltipBubble(box, BUBBLE, VIEW, "above");
    expect(placed.top + BUBBLE.height).toBeLessThanOrEqual(box.top + box.height + 8);
    expect(placed.left).toBeGreaterThanOrEqual(box.left + box.width);
    expect(tipCoversAnchor(placed, box, BUBBLE)).toBe(false);
  });

  it("flips above when below would leave the viewport", () => {
    const box = anchor(760, 200, 40, 24);
    const placed = placeTooltipBubble(box, BUBBLE, VIEW);
    expect(placed.side).toBe("above");
    expect(placed.top + BUBBLE.height).toBeLessThanOrEqual(VIEW.height - 8);
    expect(tipCoversAnchor(placed, box, BUBBLE)).toBe(false);
  });

  it("clamps horizontally inside the viewport", () => {
    const leftEdge = placeTooltipBubble(anchor(200, 0, 10, 20), BUBBLE, VIEW);
    const rightEdge = placeTooltipBubble(anchor(200, 1180, 20, 20), BUBBLE, VIEW);
    expect(leftEdge.left).toBe(8);
    expect(rightEdge.left + BUBBLE.width).toBeLessThanOrEqual(VIEW.width - 8);
  });

  it("stays finite and on-screen for degenerate geometry", () => {
    const bad = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, -50, 0];
    const sides: TipSide[] = ["above", "below", "beside"];
    for (const n of bad) {
      for (const side of sides) {
        const placed = placeTooltipBubble(
          { left: n, top: n, width: n, height: n },
          { width: n, height: n },
          { width: n, height: n },
          side,
        );
        expect(Number.isFinite(placed.left)).toBe(true);
        expect(Number.isFinite(placed.top)).toBe(true);
        expect(placed.left).toBeGreaterThanOrEqual(0);
        expect(placed.top).toBeGreaterThanOrEqual(0);
      }
    }
  });

  it("clamps a bubble larger than the viewport instead of producing a negative origin", () => {
    const placed = placeTooltipBubble(
      anchor(10, 10, 20, 20),
      { width: 4000, height: 3000 },
      { width: 320, height: 240 },
    );
    expect(placed.left).toBe(8);
    expect(placed.top).toBe(8);
    expect(Number.isFinite(placed.left)).toBe(true);
    expect(Number.isFinite(placed.top)).toBe(true);
  });

  it("does not cover the anchor whenever either side fits", () => {
    const heights = [16, 28, 48, 96];
    const tops = [40, 80, 200, 400, 700];
    for (const bubbleHeight of heights) {
      for (const top of tops) {
        for (const side of ["above", "below"] as const) {
          const box = anchor(top, 100, 32, 22);
          const placed = placeTooltipBubble(box, { width: 160, height: bubbleHeight }, VIEW, side);
          const below = box.top + box.height + 8;
          const above = box.top - bubbleHeight - 8;
          const fitsBelow = below >= 8 && below + bubbleHeight <= VIEW.height - 8;
          const fitsAbove = above >= 8 && above + bubbleHeight <= VIEW.height - 8;
          if (fitsBelow || fitsAbove) {
            expect(tipCoversAnchor(placed, box, { width: 160, height: bubbleHeight })).toBe(false);
          }
        }
      }
    }
  });
});

describe("placeTooltipBubble beside a menu", () => {
  // A header flyout's section rows: the anchor is the flyout's horizontal
  // extent over the hovered row's height. Below the row, a guide card lands on
  // the rows under it; beside the flyout it covers none of them.
  const CARD = { width: 288, height: 190 };
  const band = (left: number, top: number): TipRect => ({ left, top, width: 248, height: 28 });

  it("opens to the right of the menu, level with the hovered row", () => {
    const box = band(100, 60);
    const placed = placeTooltipBubble(box, CARD, VIEW, "beside");
    expect(placed.side).toBe("beside");
    expect(placed.left).toBe(box.left + box.width + 8);
    expect(placed.top).toBe(box.top);
    expect(tipCoversAnchor(placed, box, CARD)).toBe(false);
  });

  it("opens to the left when the menu is at the right edge", () => {
    const box = band(VIEW.width - 260, 60);
    const placed = placeTooltipBubble(box, CARD, VIEW, "beside");
    expect(placed.side).toBe("beside");
    expect(placed.left + CARD.width).toBe(box.left - 8);
    expect(tipCoversAnchor(placed, box, CARD)).toBe(false);
  });

  it("stays on screen beside a row near the bottom of the window", () => {
    const box = band(100, VIEW.height - 40);
    const placed = placeTooltipBubble(box, CARD, VIEW, "beside");
    expect(placed.top + CARD.height).toBeLessThanOrEqual(VIEW.height - 8);
    expect(tipCoversAnchor(placed, box, CARD)).toBe(false);
  });

  it("takes the roomier side and stays on screen when neither side fits", () => {
    const narrow = { width: 500, height: 600 };
    const box = band(60, 60);
    const placed = placeTooltipBubble(box, CARD, narrow, "beside");
    expect(placed.left).toBeGreaterThanOrEqual(8);
    expect(placed.left + CARD.width).toBeLessThanOrEqual(narrow.width - 8);
    expect(placed.top).toBeGreaterThanOrEqual(8);
    // The control: more room lies right of this menu (500 - 308 = 192) than
    // left of it (60), so the card is pushed as far right as the window lets it.
    expect(placed.left).toBe(narrow.width - CARD.width - 8);
  });

  it("does not cover the menu whenever either side fits", () => {
    for (const left of [0, 40, 300, 600, 900, 944]) {
      for (const top of [8, 200, 600, 770]) {
        const box = band(left, top);
        const placed = placeTooltipBubble(box, CARD, VIEW, "beside");
        const fitsRight = box.left + box.width + 8 + CARD.width <= VIEW.width - 8;
        const fitsLeft = box.left - 8 - CARD.width >= 8;
        if (fitsRight || fitsLeft) {
          expect(tipCoversAnchor(placed, box, CARD), `left ${left} top ${top}`).toBe(false);
        }
      }
    }
  });
});
