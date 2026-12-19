// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { diffPaneShown } from "./mutationRunner";

describe("the refetch after a mutation reads the screen through the feature clamp", () => {
  const onDiff = { history: "diff" };

  it("sees History → Diff when it is on", () => {
    expect(diffPaneShown("history", onDiff, [])).toBe(true);
  });

  it("does not see it when History is turned off, though the session still says History", () => {
    expect(diffPaneShown("history", onDiff, ["view:history"])).toBe(false);
  });

  it("does not see it when only the Diff section is turned off", () => {
    expect(diffPaneShown("history", onDiff, ["section:history:diff"])).toBe(false);
  });
});
