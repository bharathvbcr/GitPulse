// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { explorerLens, resetExplorerLens, setEditorLens, showExplorerRail, toggleBlameLens } from "./explorerLens";

afterEach(() => resetExplorerLens());

describe("toggleBlameLens", () => {
  it("switches between the editor and its blame, whichever way blame was opened", () => {
    toggleBlameLens();
    expect(get(explorerLens).lens).toBe("blame");
    toggleBlameLens();
    expect(get(explorerLens).lens).toBe("edit");
    setEditorLens("blame");
    toggleBlameLens();
    expect(get(explorerLens).lens).toBe("edit");
  });

  it("leaves the side column and its pending focus alone", () => {
    showExplorerRail("search");
    toggleBlameLens();
    expect(get(explorerLens)).toEqual({ rail: "search", lens: "blame", searchFocusPending: true });
  });
});
