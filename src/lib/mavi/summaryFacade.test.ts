// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it } from "vitest";
import { maviSummary } from "./summaryFacade.svelte";

afterEach(() => {
  maviSummary.register(null);
});

describe("maviSummary facade", () => {
  it("returns empty defaults before maviStore registers", () => {
    maviSummary.register(null);
    expect(maviSummary.attention()).toEqual({ needsYou: 0, failed: 0, firstNeedsYou: null });
    expect(maviSummary.summaries()).toEqual([]);
    expect(maviSummary.liveThreads()).toEqual([]);
    expect(maviSummary.diffThread("/repo")).toBeNull();
  });

  it("delegates to the registered source once maviStore loads", () => {
    maviSummary.register({
      attention: () => ({ needsYou: 2, failed: 1, firstNeedsYou: "t-1" }),
      summaries: () => [],
      liveThreads: () => [{ key: "t-1", title: "Fix tests", status: "needs_you" }],
      diffThread: (root) => (root === "/repo" ? { key: "t-1", title: "Fix tests" } : null),
    });
    expect(maviSummary.diffThread("/repo")).toEqual({ key: "t-1", title: "Fix tests" });
    expect(maviSummary.attention()).toEqual({ needsYou: 2, failed: 1, firstNeedsYou: "t-1" });
    expect(maviSummary.liveThreads()).toEqual([{ key: "t-1", title: "Fix tests", status: "needs_you" }]);
  });
});
