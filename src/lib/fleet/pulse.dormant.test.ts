// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { fleetPulse } from "./pulse";
import { readCell, UNSCANNED, type FleetRow } from "./types";

function row(label: string, commits: number): FleetRow {
  const daily = new Array<number>(90).fill(0);
  daily[89] = commits;
  const value = { windowDays: 90, commits, authors: 1, activeDays: commits ? 1 : 0, recent: commits, prior: 0, daily };
  return {
    path: `/work/${label}`,
    label,
    presence: "open",
    branch: "main",
    severity: "clean",
    headline: "clean",
    changes: UNSCANNED,
    sync: UNSCANNED,
    watchWarning: null,
    work: UNSCANNED,
    activity: UNSCANNED,
    commits: readCell(value, null),
    loc: UNSCANNED,
    storage: UNSCANNED,
    health: UNSCANNED,
    coverage: UNSCANNED,
  };
}

describe("the quiet repositories of a fleet", () => {
  it("are listed by name, whatever order the sweep read them in, apart from the busy ones", () => {
    const pulse = fleetPulse([row("web", 0), row("api", 0), row("core", 4), row("docs", 0)]);
    expect(pulse.dormant.map((entry) => entry.label)).toEqual(["api", "docs", "web"]);
    expect(pulse.busiest.map((entry) => entry.label)).toEqual(["core"]);
  });
});
