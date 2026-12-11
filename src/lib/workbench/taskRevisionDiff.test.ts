import { describe, expect, it } from "vitest";
import type { Task } from "./client";
import { diffLines, diffTaskRevisions } from "./taskRevisionDiff";

function makeTask(overrides: Partial<Task> = {}): Task {
  return {
    id: "task-1",
    revision: 1,
    updated_at: 1_700_000_000_000,
    archived: false,
    completed_at: null,
    title: "Add task history panel",
    description: "Initial description",
    kind: "feature",
    status: "backlog",
    priority: 2,
    severity: null,
    owner: null,
    due_at: null,
    labels: ["ui"],
    acceptance_criteria: [
      "List revisions newest-first in left rail",
      "Show raw JSON diff of task payload",
    ],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 10,
    locked_fields: [],
    logs: "",
    checklist: [],
    links: [],
    parent_item_id: null,
    children: { total: 0, done: 0 },
    ...overrides,
  };
}

describe("diffLines", () => {
  it("preserves unchanged context while marking removals and additions", () => {
    const lines = diffLines(["a", "b", "c"], ["a", "b2", "c", "d"]);
    expect(lines).toEqual([
      { kind: "same", text: "a" },
      { kind: "remove", text: "b" },
      { kind: "add", text: "b2" },
      { kind: "same", text: "c" },
      { kind: "add", text: "d" },
    ]);
  });
});

describe("diffTaskRevisions", () => {
  it("reports added, removed, and modified fields accurately", () => {
    const rev3 = makeTask({ revision: 3 });
    const rev4 = makeTask({
      revision: 4,
      title: "Task revision history & field diff",
      status: "in_progress",
      owner: "bharath",
      labels: [],
      acceptance_criteria: [
        "List revisions newest-first in left rail",
        "Show field-by-field diff for Title, Status, and Criteria",
        "Support restoring any revision to draft",
      ],
    });

    const diffs = diffTaskRevisions(rev3, rev4);
    expect(diffs.map((d) => [d.field, d.kind])).toEqual([
      ["title", "modified"],
      ["status", "modified"],
      ["owner", "added"],
      ["acceptance_criteria", "modified"],
      ["labels", "removed"],
    ]);

    const criteria = diffs.find((d) => d.field === "acceptance_criteria")!;
    expect(criteria.lines[0]).toEqual({
      kind: "same",
      text: "1. List revisions newest-first in left rail",
    });
    expect(criteria.lines.some((l) => l.kind === "remove" && l.text.includes("raw JSON"))).toBe(true);
    expect(criteria.lines.some((l) => l.kind === "add" && l.text.includes("restoring any revision"))).toBe(true);
  });

  it("returns empty list for identical revisions", () => {
    const rev = makeTask({ revision: 2 });
    expect(diffTaskRevisions(rev, { ...rev, revision: 3 })).toEqual([]);
  });
});
