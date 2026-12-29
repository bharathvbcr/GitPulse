// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_GRAPH_LANE_LAYOUT,
  DEFAULT_GRAPH_ORDER,
  graphOrderToArg,
  isGraphLaneLayout,
  isGraphOrder,
  laneLayoutToArg,
} from "./graphOrder";

afterEach(() => vi.unstubAllGlobals());

describe("graph order", () => {
  it("names the orders the backend knows, and leaves the default out of the request", () => {
    for (const order of ["topo", "mainline_first", "date"]) expect(isGraphOrder(order)).toBe(true);
    for (const other of ["author_date", "TOPO", "", null, 1]) expect(isGraphOrder(other)).toBe(false);
    expect(graphOrderToArg(DEFAULT_GRAPH_ORDER)).toBeNull();
    expect(graphOrderToArg("mainline_first")).toBe("mainline_first");
    expect(graphOrderToArg("date")).toBe("date");
  });

  it("does the same for the lane layouts", () => {
    expect(isGraphLaneLayout("compact") && isGraphLaneLayout("head_beside_main")).toBe(true);
    for (const other of ["wide", "COMPACT", "", null, 1]) expect(isGraphLaneLayout(other)).toBe(false);
    expect(laneLayoutToArg(DEFAULT_GRAPH_LANE_LAYOUT)).toBeNull();
    expect(laneLayoutToArg("head_beside_main")).toBe("head_beside_main");
  });
});

it.each([
  ["graphOrder", "mainline_first", "mainline_first"],
  ["graphOrder", "date", "date"],
  ["graphOrder", "author_date", "topo"],
  ["graphOrder", undefined, "topo"],
  ["graphLaneLayout", "head_beside_main", "head_beside_main"],
  ["graphLaneLayout", "wide", "compact"],
  ["graphLaneLayout", undefined, "compact"],
] as const)("%s saved as %j is %j after a restart", async (field, saved, read) => {
  const storage = {
    getItem: (key: string) =>
      key === "gitpulse_interface_prefs" ? JSON.stringify({ [field]: saved }) : null,
    setItem: () => undefined,
    removeItem: () => undefined,
  };
  vi.stubGlobal("window", { localStorage: storage, addEventListener: () => undefined });
  vi.resetModules();
  const { interfaceStore } = await import("../stores/interfaceStore");
  expect(get(interfaceStore)[field]).toBe(read);
});
