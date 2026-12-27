// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { findMatchingRows, stepMatchIndex } from "./find";
import { applyLine, emptyThread, MAX_ITEMS } from "./reduce";
import { toRows } from "./rows";
import type { TimelineItem } from "./types";

describe("in-thread timeline search", () => {
  it("matches user, assistant, tool paths, notices, and turn summaries case-insensitively", () => {
    const items: TimelineItem[] = [
      { kind: "user", id: "u1", turn: 1, text: "Check auth.ts login flow", at: 1 },
      {
        kind: "tool",
        id: "t1",
        turn: 1,
        name: "Read",
        input: { file_path: "/repo/src/auth.ts" },
        partialInput: "",
        status: "ok",
        result: "export function verifyToken() {}",
        patch: null,
        parentId: null,
        approval: null,
        background: false,
        startedAt: null,
      },
      { kind: "assistant", id: "a1", turn: 1, messageId: "m1", text: "Updated AUTH.TS to check expiry.", streaming: false, final: true },
      {
        kind: "turn_end",
        id: "e1",
        turn: 1,
        subtype: "success",
        ok: true,
        interrupted: false,
        durationMs: 100,
        costUsd: 0.01,
        summary: { category: "completed", detail: "Auth fix complete", needsAction: "" },
        history: false,
      },
    ];
    const rows = toRows(items, "/repo");
    const result = findMatchingRows(rows, "auth.ts", "/repo");
    expect(result.rowKeys).toHaveLength(3);
    expect(result.totalMatches).toBeGreaterThanOrEqual(3);
    expect(findMatchingRows(rows, "   ", "/repo")).toEqual({ rowKeys: [], totalMatches: 0, countsByKey: new Map() });
  });

  it("finds a subagent's call at any depth in the row of the Task that started it", () => {
    const thread = emptyThread();
    const call = (id: string, name: string, input: object, parent?: string) =>
      applyLine(thread, JSON.stringify({ type: "assistant", parent_tool_use_id: parent, message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] } }));
    call("task", "Task", { description: "Check" });
    call("inner", "Agent", { description: "Look deeper" }, "task");
    call("bash", "Bash", { command: "npm run needle" }, "inner");
    const rows = toRows(thread.items, null);
    expect(findMatchingRows(rows, "needle", null)).toMatchObject({ rowKeys: [rows[0]!.key], totalMatches: 1 });
  });

  it("caps search at MAX_ITEMS (4,000) rows and wraps match navigation", () => {
    const items: TimelineItem[] = Array.from({ length: MAX_ITEMS + 25 }, (_, i) => ({
      kind: "assistant" as const,
      id: `a${i}`,
      turn: i + 1,
      messageId: `m${i}`,
      text: i === 5 || i === MAX_ITEMS - 1 || i === MAX_ITEMS + 10 ? "needle here" : "filler",
      streaming: false,
      final: true,
    }));
    const rows = toRows(items, null);
    const result = findMatchingRows(rows, "needle", null);
    // Index MAX_ITEMS + 10 is beyond the 4,000-row cap.
    expect(result.rowKeys).toEqual(["a5", `a${MAX_ITEMS - 1}`]);
    expect(result.totalMatches).toBe(2);

    expect(stepMatchIndex(-1, 0, 1)).toBe(-1);
    expect(stepMatchIndex(-1, 3, 1)).toBe(0);
    expect(stepMatchIndex(-1, 3, -1)).toBe(2);
    expect(stepMatchIndex(0, 3, -1)).toBe(2);
    expect(stepMatchIndex(2, 3, 1)).toBe(0);
    expect(stepMatchIndex(0, 3, 1)).toBe(1);
  });
});
