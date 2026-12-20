// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { revealViewUnderDock, terminalDockExpanded } from "./dockExpansion";

describe("terminal dock expansion", () => {
  it("starts docked, and revealing the view shrinks an expanded dock", () => {
    expect(get(terminalDockExpanded)).toBe(false);
    terminalDockExpanded.set(true);
    revealViewUnderDock();
    expect(get(terminalDockExpanded)).toBe(false);
  });

  it("leaves a docked dock docked", () => {
    terminalDockExpanded.set(false);
    revealViewUnderDock();
    expect(get(terminalDockExpanded)).toBe(false);
  });
});
