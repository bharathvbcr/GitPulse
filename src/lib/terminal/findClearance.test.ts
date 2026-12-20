// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { linesToClearOverlay, overlayRowsFor } from "./findClearance";

describe("find bar clearance", () => {
  it("scrolls a match under the bar down below it", () => {
    expect(linesToClearOverlay(0, 3, 50)).toBe(3);
    expect(linesToClearOverlay(1, 3, 50)).toBe(2);
    expect(linesToClearOverlay(2, 3, 50)).toBe(1);
  });
  it("leaves a match that is already clear alone", () => {
    expect(linesToClearOverlay(3, 3, 50)).toBe(0);
    expect(linesToClearOverlay(20, 3, 50)).toBe(0);
  });
  it("never asks for more scrollback than there is", () => {
    expect(linesToClearOverlay(0, 3, 1)).toBe(1);
    expect(linesToClearOverlay(0, 3, 0)).toBe(0);
  });
  it("ignores a match outside the viewport and non-finite input", () => {
    expect(linesToClearOverlay(-1, 3, 50)).toBe(0);
    expect(linesToClearOverlay(Number.NaN, 3, 50)).toBe(0);
  });
  it("sizes the bar in rows", () => {
    expect(overlayRowsFor(44, 17)).toBe(3);
    expect(overlayRowsFor(10, 17)).toBe(1);
    expect(overlayRowsFor(44, 0)).toBe(0);
  });
});
