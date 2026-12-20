// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  MAX_AGENT_ACTIONS,
  appendAction,
  makeAgentAction,
  type AgentActionEntry,
} from "./activity";

function entry(i: number): AgentActionEntry {
  return {
    identity: `test:${i}`,
    id: i,
    ts: 1000 + i,
    kind: "commit",
    label: `c${i}`,
    ok: true,
    verdict: null,
  };
}

describe("appendAction", () => {
  it("appends and preserves order", () => {
    let list: AgentActionEntry[] = [];
    list = appendAction(list, entry(1));
    list = appendAction(list, entry(2));
    expect(list.map((e) => e.id)).toEqual([1, 2]);
  });

  it("drops the oldest entry past the cap and never grows past it", () => {
    let list: AgentActionEntry[] = [];
    for (let i = 0; i < MAX_AGENT_ACTIONS + 25; i++) {
      list = appendAction(list, entry(i));
    }
    expect(list).toHaveLength(MAX_AGENT_ACTIONS);
    expect(list[0].id).toBe(25);
    expect(list[list.length - 1].id).toBe(MAX_AGENT_ACTIONS + 24);
  });

  it("does not mutate the input list", () => {
    const original = [entry(1)];
    const next = appendAction(original, entry(2));
    expect(original).toHaveLength(1);
    expect(next).toHaveLength(2);
  });
});

describe("makeAgentAction", () => {
  it("assigns monotonically increasing ids and a timestamp", () => {
    const a = makeAgentAction({ kind: "push", label: "origin/main", ok: true }, 42, "/a");
    const b = makeAgentAction({ kind: "pull", label: "x", ok: false }, 43, "/b");
    expect(a.ts).toBe(42);
    expect(b.id).toBeGreaterThan(a.id);
    expect(a.identity).not.toBe(b.identity);
  });

  it("defaults verdict to null when absent", () => {
    const a = makeAgentAction({ kind: "stage", label: "f.rs", ok: true });
    expect(a.verdict).toBeNull();
  });
});
