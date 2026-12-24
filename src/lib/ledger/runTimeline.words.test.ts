// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { segmentTitle, spentSummary, type StateSegment } from "./runTimeline";

const START = Date.UTC(2026, 0, 2, 3, 4, 5);
const segment = (over: Partial<StateSegment>): StateSegment => ({
  state: "working",
  startMs: START,
  endMs: START + 185_000,
  durationMs: 185_000,
  bound: "observed",
  cause: null,
  ...over,
});

describe("segmentTitle", () => {
  it("says what the run did, since when and for how long", () => {
    expect(segmentTitle(segment({}))).toBe("Working from 2026-01-02T03:04:05.000Z, 3m 05s");
  });

  it("does not give the length of a span that is still running as its last word", () => {
    expect(segmentTitle(segment({ state: "waiting_you", bound: "now" }))).toBe(
      "Waiting for you from 2026-01-02T03:04:05.000Z, 3m 05s so far",
    );
  });

  it("says that a length is not known, and does not call it nothing", () => {
    const open = segment({ state: "unknown", endMs: null, durationMs: null, bound: "unknown" });
    expect(segmentTitle(open)).toBe("Not observed from 2026-01-02T03:04:05.000Z, length not known");
    expect(segmentTitle(segment({ endMs: START, durationMs: 0 }))).toContain(", 0ms");
  });
});

describe("spentSummary", () => {
  it("adds up the run in one order, whichever state came first, without the time after its end", () => {
    const spent = { idle: 500, ended: 9_000_000, waiting_tool: 185_000, working: 4_320_000 };
    expect(spentSummary(spent)).toBe("1h 12m working · 3m 05s waiting on a tool · 500ms idle");
    expect(spentSummary({})).toBe("");
  });
});
