// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { railGroups } from "./rail";
import type { ThreadRecord, ThreadStatus } from "./threads";

const rec = (key: string, root: string, at: number, parentKey?: string): ThreadRecord => ({
  key, sessionId: null, title: `Thread ${key}`, target: { kind: "local", root }, mode: "ask", model: null,
  conversationId: null, createdAt: 1, lastActivityAt: at, seenAt: 1, movedToTerminalAt: null, ...(parentKey ? { parentKey } : {}),
});
const records = [
  rec("p", "/code/app", 10),
  rec("q", "/code/app", 20),
  rec("c1", "/code/app-mavi-tests", 5, "p"),
  rec("c2", "/code/app-mavi-docs", 6, "p"),
  rec("lost", "/code/app-mavi-old", 1, "gone"),
];
const keys = (groups: ReturnType<typeof railGroups>) => groups.map((g) => [g.label, g.rows.map((r) => (r.child ? "  " : "") + r.record.key)]);

describe("railGroups", () => {
  it("lists children under their parent, whatever their worktree's folder is called", () => {
    expect(keys(railGroups(records, () => "idle"))).toEqual([
      ["app", ["q", "p", "  c2", "  c1"]],
      ["app-mavi-old", ["lost"]],
    ]);
  });

  it("raises the whole family when a child needs the person", () => {
    const status = (r: ThreadRecord): ThreadStatus => (r.key === "c1" ? "needs_you" : "idle");
    expect(keys(railGroups(records, status))[0]).toEqual(["app", ["p", "  c1", "  c2", "q"]]);
  });

  it("keeps a matching child's parent in view while filtering", () => {
    expect(keys(railGroups(records, () => "idle", "c1"))).toEqual([["app", ["p", "  c1"]]]);
    expect(railGroups(records, () => "idle", "nothing here")).toEqual([]);
  });
});
