// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_GRAPH_ORDER, graphOrderToArg, isGraphOrder } from "./graphOrder";

afterEach(() => vi.unstubAllGlobals());

describe("graph order", () => {
  it("names the orders the backend knows, and leaves the default out of the request", () => {
    for (const order of ["topo", "mainline_first", "date"]) expect(isGraphOrder(order)).toBe(true);
    for (const other of ["author_date", "TOPO", "", null, 1]) expect(isGraphOrder(other)).toBe(false);
    expect(graphOrderToArg(DEFAULT_GRAPH_ORDER)).toBeNull();
    expect(graphOrderToArg("mainline_first")).toBe("mainline_first");
    expect(graphOrderToArg("date")).toBe("date");
  });
});

it.each([
  ["mainline_first", "mainline_first"],
  ["date", "date"],
  ["author_date", "topo"],
  [undefined, "topo"],
])("a commit order saved as %j is %j after a restart", async (saved, read) => {
  const storage = {
    getItem: (key: string) =>
      key === "gitpulse_interface_prefs" ? JSON.stringify({ graphOrder: saved }) : null,
    setItem: () => undefined,
    removeItem: () => undefined,
  };
  vi.stubGlobal("window", { localStorage: storage, addEventListener: () => undefined });
  vi.resetModules();
  const { interfaceStore } = await import("../stores/interfaceStore");
  expect(get(interfaceStore).graphOrder).toBe(read);
});
