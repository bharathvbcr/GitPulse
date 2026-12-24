// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { rolloutTimelineRows } from "./rolloutState";
import type { RolloutInfo, RolloutState } from "./types";

const rollout = (id: string, state: RolloutState): RolloutInfo => ({
  id,
  state,
  create_time: null,
  update_time: null,
  error: null,
  commit: null,
});

describe("rolloutTimelineRows", () => {
  it("draws every rollout, in the order the service gave, with its own verdict", () => {
    const rows = rolloutTimelineRows([
      rollout("r3", { kind: "progressing" }),
      rollout("r2", { kind: "failed" }),
      rollout("r1", { kind: "succeeded" }),
    ]);
    expect(rows.map((row) => [row.id, row.phase])).toEqual([
      ["r3", "in_flight"],
      ["r2", "settled_bad"],
      ["r1", "settled_ok"],
    ]);
    expect(rolloutTimelineRows([])).toEqual([]);
  });
});
