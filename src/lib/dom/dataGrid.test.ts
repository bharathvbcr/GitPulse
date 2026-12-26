// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { focusGridCell, nextGridCell } from "./dataGrid";

type Modifiers = Partial<Record<"ctrlKey" | "altKey" | "metaKey" | "shiftKey", boolean>>;

function press(row: number, col: number, key: string, modifiers: Modifiers = {}) {
  return nextGridCell({ row, col }, 7, 24, {
    key,
    ctrlKey: false,
    altKey: false,
    metaKey: false,
    shiftKey: false,
    ...modifiers,
  });
}

describe("nextGridCell", () => {
  it("moves one cell in each direction", () => {
    expect(press(3, 5, "ArrowUp")).toEqual({ row: 2, col: 5 });
    expect(press(3, 5, "ArrowDown")).toEqual({ row: 4, col: 5 });
    expect(press(3, 5, "ArrowLeft")).toEqual({ row: 3, col: 4 });
    expect(press(3, 5, "ArrowRight")).toEqual({ row: 3, col: 6 });
  });

  it("stays put at every edge and still claims the key", () => {
    expect(press(0, 0, "ArrowUp")).toEqual({ row: 0, col: 0 });
    expect(press(0, 0, "ArrowLeft")).toEqual({ row: 0, col: 0 });
    expect(press(6, 23, "ArrowDown")).toEqual({ row: 6, col: 23 });
    expect(press(6, 23, "ArrowRight")).toEqual({ row: 6, col: 23 });
  });

  it("takes Home and End along the row, and with Control to the grid corners", () => {
    expect(press(3, 5, "Home")).toEqual({ row: 3, col: 0 });
    expect(press(3, 5, "End")).toEqual({ row: 3, col: 23 });
    expect(press(3, 5, "Home", { ctrlKey: true })).toEqual({ row: 0, col: 0 });
    expect(press(3, 5, "End", { ctrlKey: true })).toEqual({ row: 6, col: 23 });
  });

  it("leaves other keys and app shortcuts alone", () => {
    for (const key of ["Tab", "Enter", " ", "Escape", "a"]) expect(press(3, 5, key), key).toBeNull();
    expect(press(3, 5, "ArrowLeft", { ctrlKey: true })).toBeNull();
    expect(press(3, 5, "ArrowLeft", { altKey: true })).toBeNull();
    expect(press(3, 5, "Home", { metaKey: true })).toBeNull();
    expect(press(3, 5, "ArrowRight", { shiftKey: true })).toBeNull();
  });

  it("answers null for an empty grid", () => {
    const event = { key: "End", ctrlKey: false, altKey: false, metaKey: false, shiftKey: false };
    expect(nextGridCell({ row: 0, col: 0 }, 0, 24, event)).toBeNull();
    expect(nextGridCell({ row: 0, col: 0 }, 7, 0, event)).toBeNull();
  });
});

describe("focusGridCell", () => {
  it("focuses the addressed cell and tolerates a missing grid", () => {
    const focus = vi.fn();
    const querySelector = vi.fn(() => ({ focus }));
    focusGridCell({ querySelector } as unknown as ParentNode, { row: 2, col: 7 });
    expect(querySelector).toHaveBeenCalledWith('[data-grid-row="2"][data-grid-col="7"]');
    expect(focus).toHaveBeenCalledTimes(1);
    expect(() => focusGridCell(null, { row: 0, col: 0 })).not.toThrow();
  });
});
