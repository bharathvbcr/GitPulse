// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { Task } from "./client";
import { diffLines, diffTaskRevisions } from "./taskRevisionDiff";

const saved = (over: Partial<Task> = {}): Task => ({
  id: "t1", revision: 1, updated_at: 1, title: "Retry uploads", description: "one\ntwo", kind: "feature", status: "backlog", priority: 2,
  severity: null, owner: null, due_at: null, labels: ["net"], acceptance_criteria: ["Backs off"], repository_ids: ["r1"], primary_repository_id: "r1",
  home_workspace_id: null, position: 1, archived: false, completed_at: null, checklist: [], links: [], ...over,
});
const changes = (older: Partial<Task>, newer: Partial<Task>) => diffTaskRevisions(saved(older), saved(newer), new Map([["r1", "app"], ["w1", "Work"]]));

describe("diffLines", () => {
  it("keeps unchanged lines in place between removals and additions", () => {
    expect(diffLines(["a", "b", "c", "x", "d"], ["a", "b2", "c", "y", "d", "e"]).map((line) => `${line.kind[0]}${line.text}`))
      .toEqual(["sa", "rb", "ab2", "sc", "rx", "ay", "sd", "ae"]);
  });

  it("does not match repeated lines twice when one side is a prefix of the other", () => {
    expect(diffLines(["a"], ["a", "a"]).map((line) => line.kind)).toEqual(["same", "add"]);
    expect(diffLines(["a", "a"], ["a"]).map((line) => line.kind)).toEqual(["same", "remove"]);
  });

  it("shows a block too large to match as removed, then added, and loses no line", () => {
    const lines = diffLines(Array.from({ length: 300 }, (_, i) => `old ${i}`), Array.from({ length: 300 }, (_, i) => `new ${i}`));
    expect(lines.filter((line) => line.kind === "remove")).toHaveLength(300);
    expect(lines.filter((line) => line.kind === "add")).toHaveLength(300);
  });
});

describe("diffTaskRevisions", () => {
  it("lists only the fields that changed, in words a person reads", () => {
    const listed = changes({}, { title: "Retry failed uploads", status: "in_progress", priority: 0, owner: "sam", labels: [], home_workspace_id: "w1", archived: true });
    expect(listed.map((entry) => [entry.label, ...entry.lines.map((line) => `${line.kind} ${line.text}`)])).toEqual([
      ["Title", "remove Retry uploads", "add Retry failed uploads"],
      ["Status", "remove Backlog", "add In progress"],
      ["Archived", "remove On the board", "add In the archive"],
      ["Priority", "remove Normal", "add Urgent"],
      ["Owner", "add sam"],
      ["Labels", "remove net"],
      ["Home workspace", "add Work"],
    ]);
  });

  it("names a changed primary repository and a ticked checklist item", () => {
    const listed = changes(
      { repository_ids: ["r1", "r9"], checklist: [{ text: "Write it", done: false }] },
      { repository_ids: ["r1", "r9"], primary_repository_id: "r9", checklist: [{ text: "Write it", done: true }] },
    );
    expect(listed.find((entry) => entry.field === "repository_ids")!.lines.map((line) => line.text)).toEqual(["app (primary)", "r9", "app", "r9 (primary)"]);
    expect(listed.find((entry) => entry.field === "checklist")!.lines.map((line) => line.text)).toEqual(["[ ] Write it", "[x] Write it"]);
  });

  it("says which wording a person told Manvi to keep, and nothing when an older save names no locks", () => {
    expect(changes({}, { locked_fields: ["title"] })).toEqual([{ field: "locked_fields", label: "Kept as written", lines: [{ kind: "add", text: "Title" }] }]);
    expect(changes({}, { locked_fields: [] })).toEqual([]);
  });

  it("says nothing changed for a move within a column", () => {
    expect(changes({}, { revision: 2, position: 9, updated_at: 5 })).toEqual([]);
  });

  it("folds unchanged lines and bounds what one field draws", () => {
    const old = Array.from({ length: 50 }, (_, i) => `line ${i}`);
    const [description] = changes({ description: old.join("\n") }, { description: [...old, "added"].join("\n") });
    expect(description.lines.map((line) => line.text)).toEqual(["48 unchanged lines", "line 48", "line 49", "added"]);
    const [logs] = changes({ logs: "" }, { logs: Array.from({ length: 5_000 }, (_, i) => `log ${i}`).join("\n") });
    expect(logs.lines).toHaveLength(201);
    expect(logs.lines.at(-1)).toEqual({ kind: "gap", text: "4800 more lines not shown" });
  });
});
