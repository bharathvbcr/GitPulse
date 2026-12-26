// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { buildHistoryRows, dayLabel, filterEntries, historyStep, nearestLine, previousVersion, versionLabel } from "./model";
import type { FileHistoryEntry } from "./types";

const NOW = new Date(2026, 11, 25, 15, 0).getTime();
const at = (daysAgo: number, hour = 12) => new Date(2026, 11, 25 - daysAgo, hour).getTime() / 1000;
const entry = (id: string, extra: Partial<FileHistoryEntry> = {}): FileHistoryEntry => ({
  commit_id: id, author: "Ada", timestamp: at(0), summary: `change ${id}`, path: "b.ts", previous_path: null, change: "modified", additions: 1, deletions: 1, ...extra,
});

describe("the history list", () => {
  it("groups by local day, puts uncommitted changes first and marks a rename under its commit", () => {
    const rows = buildHistoryRows(
      [entry("3"), entry("2", { timestamp: at(1), change: "renamed", previous_path: "a.ts" }), entry("1", { timestamp: at(1, 9), path: "a.ts" })],
      { uncommitted: true, hasMore: true, now: NOW },
    );
    expect(rows.map((row) => row.kind)).toEqual(["uncommitted", "day", "commit", "day", "commit", "rename", "commit", "more"]);
    expect(rows.filter((row) => row.kind === "day").map((row) => row.label)).toEqual(["Today", "Yesterday"]);
    expect(rows[5]).toMatchObject({ from: "a.ts", to: "b.ts", copied: false });
    expect(new Set(rows.map((row) => row.key)).size).toBe(rows.length);
  });

  it("keeps row keys apart when author dates put one day in twice", () => {
    const rows = buildHistoryRows([entry("3"), entry("2", { timestamp: at(3) }), entry("1")], { uncommitted: false, hasMore: false, now: NOW });
    expect(rows.filter((row) => row.kind === "day")).toHaveLength(3);
    expect(new Set(rows.map((row) => row.key)).size).toBe(rows.length);
  });

  it("names the year only when it is another one, and never invents a date", () => {
    expect(dayLabel(new Date(2025, 0, 3).getTime(), NOW)).toContain("2025");
    expect(dayLabel(new Date(2026, 0, 3).getTime(), NOW)).not.toContain("2026");
    expect(dayLabel(0, NOW)).toBe("Unknown date");
  });

  it("filters on message, author, id and either path, every word", () => {
    const entries = [entry("abc1", { summary: "Fix the parser" }), entry("def2", { author: "Bob", previous_path: "old.ts" })];
    expect(filterEntries(entries, " PARSER ada ")).toEqual([entries[0]]);
    expect(filterEntries(entries, "def2")).toEqual([entries[1]]);
    expect(filterEntries(entries, "old.ts")).toEqual([entries[1]]);
    expect(filterEntries(entries, "parser bob")).toEqual([]);
    expect(filterEntries(entries, "  ")).toBe(entries);
  });
});

describe("stepping", () => {
  const list = [entry("3"), entry("2"), entry("1")];
  it("goes back from the current file to the newest commit, and forward from it to the current file", () => {
    expect(historyStep(list, null, 1, false)).toEqual({ to: "entry", entry: list[0] });
    expect(historyStep(list, list[0], -1, false)).toEqual({ to: "current" });
    expect(historyStep(list, null, -1, false)).toBeNull();
    expect(historyStep(list, list[0], 1, false)).toEqual({ to: "entry", entry: list[1] });
  });
  it("asks for more at the end of what is loaded, and stops at the real end", () => {
    expect(historyStep(list, list[2], 1, true)).toEqual({ to: "load" });
    expect(historyStep(list, list[2], 1, false)).toBeNull();
    expect(historyStep([], null, 1, false)).toBeNull();
  });
  it("only leads back from a version the list no longer holds", () => {
    expect(historyStep(list, entry("gone"), 1, true)).toBeNull();
    expect(historyStep(list, entry("gone"), -1, true)).toEqual({ to: "current" });
  });
  it("labels a version by its place and says when older ones are not loaded", () => {
    expect(versionLabel(2, 40, true)).toBe("Version 3 of 40+");
    expect(versionLabel(2, 40, false)).toBe("Version 3 of 40");
    expect(versionLabel(-1, 40, false)).toBeNull();
  });
  it("names the parent version under the file's name there, and none for an added file", () => {
    expect(previousVersion(entry("x", { change: "renamed", previous_path: "a.ts" }))).toEqual({ revision: "x^", path: "a.ts" });
    expect(previousVersion(entry("x"))).toEqual({ revision: "x^", path: "b.ts" });
    expect(previousVersion(entry("x", { change: "added" }))).toBeNull();
  });
});

describe("keeping the place", () => {
  const lines = Array.from({ length: 50 }, (_, i) => `const line${i} = ${i};`);
  it("follows a line that moved", () => {
    expect(nearestLine(lines, ["// one", "// two", ...lines], 30)).toBe(32);
    expect(nearestLine(["// one", "// two", ...lines], lines, 32)).toBe(30);
  });
  it("looks past a blank or changed top line", () => {
    const from = [...lines];
    from[10] = "";
    from[11] = "something new";
    expect(nearestLine(from, ["// added", ...lines], 10)).toBe(11);
  });
  it("prefers the nearest of several twins, and stays inside a shorter file", () => {
    expect(nearestLine(["a", "b", "return x;"], ["return x;", "c", "d", "return x;"], 2)).toBe(3);
    expect(nearestLine(lines, ["nothing alike"], 40)).toBe(0);
    expect(nearestLine([], [], 0)).toBe(0);
  });
});
