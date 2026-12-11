import { describe, expect, it } from "vitest";
import type { BoardEvent } from "./client";
import {
  eventCategory,
  eventSubject,
  eventTaskId,
  formatEventKind,
  matchesActivityFilter,
  mergeBoardEvents,
} from "./boardActivity";

function ev(overrides: Partial<BoardEvent> = {}): BoardEvent {
  return {
    sequence: 1,
    kind: "items.put",
    entity_id: "task-42",
    revision: 2,
    at: 1_700_000_000_000,
    payload: { item: { title: "Ship activity drawer" } },
    ...overrides,
  };
}

describe("boardActivity helpers", () => {
  it("classifies and filters events by category", () => {
    expect(eventCategory("items.put")).toBe("items");
    expect(eventCategory("runs.launch_managed")).toBe("runs");
    expect(eventCategory("enhancements.accept")).toBe("enhancements");
    expect(eventCategory("workspaces.put")).toBe("workspaces");
    expect(eventCategory("decisions.decide")).toBe("other");

    const itemEv = ev({ kind: "items.put" });
    expect(matchesActivityFilter(itemEv, "all")).toBe(true);
    expect(matchesActivityFilter(itemEv, "items")).toBe(true);
    expect(matchesActivityFilter(itemEv, "runs")).toBe(false);
  });

  it("formats event kinds without exposing snake_case", () => {
    expect(formatEventKind("items.put")).toBe("Task saved");
    expect(formatEventKind("runs.launch_managed")).toBe("Agent run started");
    expect(formatEventKind("custom.new_event")).toBe("Custom new event");
  });

  it("extracts subject and navigable task id", () => {
    const taskEv = ev();
    expect(eventSubject(taskEv)).toBe("Ship activity drawer");
    expect(eventTaskId(taskEv)).toBe("task-42");

    const runEv = ev({
      kind: "runs.launch_managed",
      entity_id: "run-9",
      payload: { item: { task_id: "task-99", task_title: "Fix diff" } },
    });
    expect(eventSubject(runEv)).toBe("Fix diff");
    expect(eventTaskId(runEv)).toBe("task-99");

    const wsEv = ev({ kind: "workspaces.put", entity_id: "ws-1", payload: {} });
    expect(eventTaskId(wsEv)).toBeNull();
  });

  it("merges pages newest-first without duplicates", () => {
    const merged = mergeBoardEvents(
      [ev({ sequence: 2 }), ev({ sequence: 1 })],
      [ev({ sequence: 2 }), ev({ sequence: 3 })],
    );
    expect(merged.map((r) => r.sequence)).toEqual([3, 2, 1]);
  });
});
