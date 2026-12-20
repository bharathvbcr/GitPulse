// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { LAYERS } from "./layers";

describe("LAYERS", () => {
  it("stacks drop overlay < menus/modals < prompt < tooltip", () => {
    expect(LAYERS.DROP_OVERLAY).toBeLessThan(LAYERS.MENU);
    expect(LAYERS.DROP_OVERLAY).toBeLessThan(LAYERS.MODAL);
    expect(LAYERS.DROP_OVERLAY).toBeLessThan(LAYERS.TOUR);
    expect(LAYERS.TOUR).toBeLessThan(LAYERS.MENU);
    expect(LAYERS.MENU).toBe(LAYERS.MODAL);
    expect(LAYERS.MODAL).toBeLessThan(LAYERS.PROMPT);
    expect(LAYERS.PROMPT).toBeLessThan(LAYERS.TOOLTIP);
  });
});
