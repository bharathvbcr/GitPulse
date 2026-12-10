import { describe, expect, it } from "vitest";
import { toRows } from "./rows";
import { findMatchingRowKeys, stepMatchIndex } from "./timelineSearch";
import type { TimelineItem } from "./types";

describe("timelineSearch", () => {
  const items: TimelineItem[] = [
    { kind: "user", id: "u1", turn: 1, text: "Investigate auth timeout in src/auth.rs", at: 1 },
    {
      kind: "tool",
      id: "t1",
      turn: 1,
      name: "Read",
      input: { file_path: "/repo/src/auth.rs" },
      partialInput: "",
      status: "ok",
      result: "",
      patch: null,
      parentId: null,
      approval: null,
      background: false,
      startedAt: null,
    },
    { kind: "assistant", id: "a1", turn: 1, messageId: "m1", text: "Found clock skew in token refresh.", streaming: false, final: true },
    { kind: "notice", id: "n1", turn: 1, tone: "warn", text: "Earlier turns were truncated." },
    {
      kind: "turn_end",
      id: "e1",
      turn: 1,
      subtype: "success",
      ok: true,
      interrupted: false,
      durationMs: 120,
      costUsd: 0.01,
      summary: { category: "completed", detail: "Patched token refresh.", needsAction: "Run CI" },
      history: false,
    },
  ];
  const rows = toRows(items, "/repo");

  it("matches case-insensitively across user, tool, assistant, notice, and turn summary rows", () => {
    expect(findMatchingRowKeys(rows, "", "/repo")).toEqual([]);
    expect(findMatchingRowKeys(rows, "   ", "/repo")).toEqual([]);
    expect(findMatchingRowKeys(rows, "AUTH.RS", "/repo")).toEqual([rows[0]!.key, rows[1]!.key]);
    expect(findMatchingRowKeys(rows, "token refresh", "/repo")).toEqual([rows[2]!.key, rows[4]!.key]);
    expect(findMatchingRowKeys(rows, "truncated", "/repo")).toEqual([rows[3]!.key]);
    expect(findMatchingRowKeys(rows, "run ci", "/repo")).toEqual([rows[4]!.key]);
  });

  it("wraps next and previous match navigation cleanly", () => {
    expect(stepMatchIndex(0, 0, 1)).toBe(-1);
    expect(stepMatchIndex(0, 3, 1)).toBe(1);
    expect(stepMatchIndex(2, 3, 1)).toBe(0);
    expect(stepMatchIndex(0, 3, -1)).toBe(2);
    expect(stepMatchIndex(-1, 3, 1)).toBe(0);
    expect(stepMatchIndex(-1, 3, -1)).toBe(2);
  });
});
