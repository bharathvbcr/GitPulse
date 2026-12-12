import { describe, expect, it } from "vitest";
import type { Task, TaskCard } from "./client";
import {
  allLoadedCards,
  canQuickEnhance,
  cardChrome,
  cardMatchesFacet,
  collectFacetOptions,
  dayStartSec,
  dueInRange,
  dueState,
  emptyFacet,
  enhanceableFields,
  facetActive,
  hiddenTaskDetails,
  normalizePriority,
  partitionLanes,
  priorityLabel,
  applyOrganizedPriority,
  listRows,
  priorityOrderNote,
  reorderPlan,
  sortByPriority,
  visibleHiddenDetails,
} from "./taskOrganize";

function card(over: Partial<TaskCard> = {}): TaskCard {
  return {
    id: "t1",
    revision: 1,
    updated_at: 1,
    title: "A",
    kind: "bug",
    status: "backlog",
    priority: 1,
    severity: "high",
    owner: "Pat",
    due_at: 100,
    labels: ["ui", "drag", "extra"],
    repository_ids: ["r1", "r2"],
    primary_repository_id: "r1",
    home_workspace_id: null,
    position: 1,
    archived: false,
    completed_at: null,
    ...over,
  };
}

const task: Task = {
  ...card(),
  checklist: [],
  links: [],
  description: "Keep the original error E42",
  acceptance_criteria: ["Reproduce", " "],
  locked_fields: ["title"],
};

describe("normalizePriority", () => {
  it("accepts numbers 0-3 and their numeric strings, and 'all' for the rest", () => {
    expect([0, 1, 2, 3, "0", "3"].map(normalizePriority)).toEqual([0, 1, 2, 3, 0, 3]);
    for (const bad of [
      true,
      false,
      1.5,
      -1,
      4,
      "4",
      "",
      "all",
      "high",
      " 1",
      Number.NaN,
      null,
      undefined,
      [1],
    ]) {
      expect(normalizePriority(bad)).toBe("all");
    }
  });
});

describe("facets", () => {
  it("starts inactive and becomes active on any constraint", () => {
    expect(facetActive(emptyFacet())).toBe(false);
    expect(facetActive({ ...emptyFacet(), kind: "bug" })).toBe(true);
  });

  it("filters by each facet independently and refuses mismatches", () => {
    const now = 50;
    expect(cardMatchesFacet(card(), emptyFacet(), now)).toBe(true);
    expect(cardMatchesFacet(card(), { ...emptyFacet(), priority: 0 }, now)).toBe(false);
    expect(
      cardMatchesFacet(card(), { ...emptyFacet(), priority: "1" as unknown as number }, now),
    ).toBe(true);
    expect(cardMatchesFacet(card(), { ...emptyFacet(), kind: "feature" }, now)).toBe(false);
    expect(cardMatchesFacet(card(), { ...emptyFacet(), owner: "Pat" }, now)).toBe(true);
    expect(cardMatchesFacet(card({ owner: null }), { ...emptyFacet(), owner: "Pat" }, now)).toBe(
      false,
    );
    expect(cardMatchesFacet(card(), { ...emptyFacet(), label: "missing" }, now)).toBe(false);
    expect(cardMatchesFacet(card(), { ...emptyFacet(), due: "overdue" }, 200)).toBe(true);
    expect(cardMatchesFacet(card({ due_at: null }), { ...emptyFacet(), due: "none" }, now)).toBe(
      true,
    );
    // Any linked repository counts, not only the primary one.
    expect(cardMatchesFacet(card(), { ...emptyFacet(), repository: "r2" }, now)).toBe(true);
    expect(cardMatchesFacet(card(), { ...emptyFacet(), repository: "r9" }, now)).toBe(false);
  });

  it("is active while a repository is chosen", () => {
    expect(facetActive({ ...emptyFacet(), repository: "r1" })).toBe(true);
  });

  it("collects sorted unique kinds, owners and labels from loaded cards", () => {
    const options = collectFacetOptions([
      card({ kind: "bug", owner: "Zed", labels: ["b"] }),
      card({ id: "t2", kind: "feature", owner: "Ann", labels: ["a", "b"] }),
      card({ id: "t3", kind: "bug", owner: "  ", labels: [] }),
    ]);
    expect(options.kinds).toEqual(["bug", "feature"]);
    expect(options.owners).toEqual(["Ann", "Zed"]);
    expect(options.labels).toEqual(["a", "b"]);
    expect(options.repositories).toEqual(["r1", "r2"]);
  });
});

describe("due and chrome", () => {
  it("classifies due dates without inventing a due for empty or hostile values", () => {
    expect(dueState(null, 10)).toBe("none");
    expect(dueState(0, 10)).toBe("none");
    expect(dueState(-1, 10)).toBe("none");
    expect(dueState(5, 10)).toBe("overdue");
    expect(dueState(10 + 60, 10)).toBe("soon");
    expect(dueState(10 + 8 * 24 * 60 * 60, 10)).toBe("later");
  });

  it("counts extra repos and labels without restating the card face", () => {
    const chrome = cardChrome(card(), 200);
    expect(chrome.extraRepos).toBe(1);
    expect(chrome.extraLabels).toBe(1);
    expect(chrome.owner).toBe("Pat");
    expect(chrome.due).toBe("overdue");
  });
});

describe("hidden details and enhance gate", () => {
  it("surfaces fields the board card hides, including empty ones", () => {
    const details = hiddenTaskDetails(task, (id) => ({ r2: "Manvi" })[id]);
    const byKey = Object.fromEntries(details.map((row) => [row.key, row]));
    expect(byKey.description.value).toContain("E42");
    expect(byKey.criteria.value).toContain("Reproduce");
    expect(byKey.repos.value).toBe("Manvi");
    expect(byKey.locks.value).toBe("Title");
    expect(
      hiddenTaskDetails(
        { ...task, description: "", acceptance_criteria: [] },
        () => undefined,
      ).filter((row) => row.key === "description")[0].empty,
    ).toBe(true);
    const emptyish = hiddenTaskDetails({ ...task, owner: null, severity: null }, () => undefined);
    expect(visibleHiddenDetails(emptyish, false).every((row) => !row.empty)).toBe(true);
    expect(visibleHiddenDetails(emptyish, true).length).toBe(emptyish.length);
  });

  it("will not start an enhancement when Manvi or fields are unavailable", () => {
    expect(enhanceableFields(task)).toEqual(["description"]);
    expect(canQuickEnhance(task, null, null).ok).toBe(false);
    expect(canQuickEnhance(task, { provider: "", model: "m" }, null).ok).toBe(false);
    expect(canQuickEnhance(task, { provider: "local", model: "m" }, "Manvi down").ok).toBe(false);
    expect(
      canQuickEnhance(
        { locked_fields: ["title", "description"] },
        { provider: "local", model: "m" },
        null,
      ),
    ).toMatchObject({ ok: false });
    expect(canQuickEnhance(task, { provider: "local", model: "m" }, null)).toEqual({
      ok: true,
      fields: ["description"],
    });
  });
});

describe("allLoadedCards", () => {
  it("deduplicates cards that appear if a walk revisits a page", () => {
    const cards = allLoadedCards({
      backlog: { items: [card(), card({ id: "t2" })] },
      ready: { items: [card({ id: "t1", status: "ready" })] },
    });
    expect(cards.map((c) => c.id)).toEqual(["t1", "t2"]);
  });
});

describe("reorderPlan", () => {
  it("produces unique, increasing integer positions in the requested order", () => {
    const { cards, positions } = reorderPlan(
      [card({ id: "a", position: 10 }), card({ id: "c", position: 11 })],
      card({ id: "b", position: 10 }),
      1,
    );
    expect(cards.map((entry) => entry.id)).toEqual(["a", "b", "c"]);
    expect(positions.a).toBeLessThan(positions.b);
    expect(positions.b).toBeLessThan(positions.c);
    expect(Object.values(positions).every(Number.isSafeInteger)).toBe(true);
  });

  it("clamps an out-of-range index to the ends instead of dropping the card", () => {
    const items = [card({ id: "a" }), card({ id: "b" })];
    expect(reorderPlan(items, card({ id: "c" }), -50).cards.map((entry) => entry.id)).toEqual([
      "c",
      "a",
      "b",
    ]);
    expect(reorderPlan(items, card({ id: "c" }), 50).cards.map((entry) => entry.id)).toEqual([
      "a",
      "b",
      "c",
    ]);
  });

  it("re-spaces a dense column without colliding or exceeding the safe integer range", () => {
    const items = Array.from({ length: 2_000 }, (_, i) => card({ id: `t${i}`, position: i }));
    const { cards, positions } = reorderPlan(items, items[1_999], 0);
    expect(cards[0].id).toBe("t1999");
    expect(cards).toHaveLength(2_000);
    const values = Object.values(positions);
    expect(new Set(values).size).toBe(2_000);
    expect(values.every(Number.isSafeInteger)).toBe(true);
    expect(Math.max(...values)).toBeLessThan(Number.MAX_SAFE_INTEGER);
  });
});

describe("partitionLanes", () => {
  const label = (status: string) => status.toUpperCase();
  const order = ["backlog", "ready", "in_progress", "review", "done"] as const;
  it("puts every card in exactly one lane, unassigned last, keeping card order", () => {
    const cards = [
      card({ id: "a", owner: "Zoe" }),
      card({ id: "b", owner: null }),
      card({ id: "c", owner: " Ada " }),
      card({ id: "d", owner: "Zoe" }),
    ];
    const lanes = partitionLanes(cards, "owner", label, order);
    expect(lanes.map((lane) => [lane.label, lane.cards.map((item) => item.id)])).toEqual([
      ["Ada", ["c"]],
      ["Zoe", ["a", "d"]],
      ["Unassigned", ["b"]],
    ]);
    expect(lanes.flatMap((lane) => lane.cards).length).toBe(cards.length);
  });
  it("lanes by first label, so a card with several labels is drawn once", () => {
    const lanes = partitionLanes(
      [
        card({ id: "a", labels: ["ui", "ci"] }),
        card({ id: "b", labels: [] }),
        card({ id: "c", labels: [" ", "ci"] }),
      ],
      "label",
      label,
      order,
    );
    expect(lanes.map((lane) => [lane.key, lane.cards.map((item) => item.id)])).toEqual([
      ["label:ci", ["c"]],
      ["label:ui", ["a"]],
      ["label:", ["b"]],
    ]);
    expect(lanes.at(-1)?.label).toBe("No label");
  });
  it("orders status lanes by the board's status order, not by name", () => {
    const lanes = partitionLanes(
      [
        card({ id: "a", status: "review" }),
        card({ id: "b", status: "backlog" }),
        card({ id: "c", status: "ready" }),
      ],
      "status",
      label,
      order,
    );
    expect(lanes.map((lane) => lane.label)).toEqual(["BACKLOG", "READY", "REVIEW"]);
  });
});

describe("severity facet", () => {
  it('matches case-insensitively, and "" means no severity', () => {
    const high = card({ severity: "High" }),
      none = card({ id: "t2", severity: null }),
      blank = card({ id: "t3", severity: "  " });
    expect(cardMatchesFacet(high, { ...emptyFacet(), severity: "high" }, 0)).toBe(true);
    expect(cardMatchesFacet(none, { ...emptyFacet(), severity: "high" }, 0)).toBe(false);
    expect(
      [high, none, blank]
        .filter((c) => cardMatchesFacet(c, { ...emptyFacet(), severity: "" }, 0))
        .map((c) => c.id),
    ).toEqual(["t2", "t3"]);
  });
  it("counts as an active filter and offers each spelling once", () => {
    expect(facetActive({ ...emptyFacet(), severity: "high" })).toBe(true);
    expect(facetActive(emptyFacet())).toBe(false);
    expect(
      collectFacetOptions([
        card({ severity: "High" }),
        card({ id: "b", severity: "high" }),
        card({ id: "c", severity: null }),
        card({ id: "d", severity: "critical" }),
      ]).severities,
    ).toEqual(["critical", "High"]);
  });
  it("combines with the other filters", () => {
    const facet = { ...emptyFacet(), severity: "high", priority: 1, kind: "bug" };
    expect(cardMatchesFacet(card(), facet, 0)).toBe(true);
    expect(cardMatchesFacet(card({ priority: 2 }), facet, 0)).toBe(false);
    expect(cardMatchesFacet(card({ kind: "feature" }), facet, 0)).toBe(false);
  });
});

describe("sortByPriority", () => {
  const c = (id: string, priority: number, due_at: number | null = null) =>
    card({ id, priority, due_at });
  it("puts urgent first, then the earlier due date, then the board's own order", () => {
    const board = [
      c("low", 3),
      c("n1", 2),
      c("urgent", 0),
      c("n-due", 2, 500),
      c("n2", 2),
      c("high", 1),
    ];
    expect(sortByPriority(board).map((x) => x.id)).toEqual([
      "urgent",
      "high",
      "n-due",
      "n1",
      "n2",
      "low",
    ]);
  });
  it("does not mutate its input and reads an out-of-range priority as normal", () => {
    const board = [c("a", 9), c("b", 0)];
    expect(sortByPriority(board).map((x) => x.id)).toEqual(["b", "a"]);
    expect(board.map((x) => x.id)).toEqual(["a", "b"]);
    expect(sortByPriority([])).toEqual([]);
  });
  it("names priorities for chips and screen readers", () => {
    expect([0, 1, 2, 3, 7, null].map(priorityLabel)).toEqual([
      "Urgent",
      "High",
      "Normal",
      "Low",
      "Normal",
      "Normal",
    ]);
  });
  it("sorts an urgent card from a later page ahead of a normal card from the first", () => {
    const page1 = [card({ id: "normal", priority: 2, due_at: null })];
    const page2 = [card({ id: "urgent", priority: 0, due_at: null })];
    expect(sortByPriority([...page1, ...page2]).map((row) => row.id)).toEqual(["urgent", "normal"]);
    expect(priorityOrderNote(page1.length, page1.length + page2.length)).toBe(
      "Priority first ordered the 1 loaded card. 1 card is later in this column and not in this order.",
    );
    expect(priorityOrderNote(30, 50)).toBe(
      "Priority first ordered the 30 loaded cards. 20 cards are later in this column and not in this order.",
    );
    expect(priorityOrderNote(50, 50)).toBeNull();
    expect(priorityOrderNote(60, 50)).toBeNull();
  });
});

describe("applyOrganizedPriority", () => {
  const proposed = { id: "t1", revision: 4, from: 2, to: 0 };
  it("does not write when the task was edited since the proposal", async () => {
    let writes = 0;
    const decision = await applyOrganizedPriority(
      proposed,
      { id: "t1", revision: 5, priority: 2 },
      async () => {
        writes += 1;
        return { priority: 0 };
      },
    );
    expect(decision).toEqual({ action: "refuse", reason: "edited" });
    expect(writes).toBe(0);
  });
  it("does not write when the priority moved, the id differs, or the priority is already the target", async () => {
    let writes = 0;
    const write = async () => {
      writes += 1;
      return { priority: 0 };
    };
    expect(
      await applyOrganizedPriority(proposed, { id: "t1", revision: 4, priority: 1 }, write),
    ).toEqual({ action: "refuse", reason: "priority_moved" });
    expect(
      await applyOrganizedPriority(proposed, { id: "other", revision: 4, priority: 2 }, write),
    ).toEqual({ action: "refuse", reason: "different_task" });
    expect(
      await applyOrganizedPriority(proposed, { id: "t1", revision: 4, priority: 0 }, write),
    ).toEqual({ action: "unchanged" });
    expect(writes).toBe(0);
  });
  it("writes only the proposed priority when the task is still the one that was read", async () => {
    const seen: number[] = [];
    const decision = await applyOrganizedPriority(
      proposed,
      { id: "t1", revision: 4, priority: 2 },
      async (priority) => {
        seen.push(priority);
        return { priority };
      },
    );
    expect(decision).toEqual({ action: "apply" });
    expect(seen).toEqual([0]);
  });
});

describe("listRows", () => {
  const c = (
    id: string,
    status: TaskCard["status"],
    priority: number,
    due_at: number | null = null,
  ) => card({ id, status, priority, due_at });
  const columns = [
    [c("backlog-low", "backlog", 3), c("backlog-urgent", "backlog", 0)],
    [c("ready-high", "ready", 1), c("ready-normal", "ready", 2, 50)],
    [c("done-urgent", "done", 0, 10)],
  ];
  it("keeps the columns in order under board order", () => {
    expect(listRows(columns, "board").map((x) => x.id)).toEqual([
      "backlog-low",
      "backlog-urgent",
      "ready-high",
      "ready-normal",
      "done-urgent",
    ]);
  });
  it("puts the most urgent row first across every status under priority order", () => {
    expect(listRows(columns, "priority").map((x) => x.id)).toEqual([
      "done-urgent",
      "backlog-urgent",
      "ready-high",
      "ready-normal",
      "backlog-low",
    ]);
  });
  it("draws nothing from no columns and leaves its input alone", () => {
    expect(listRows([], "priority")).toEqual([]);
    expect(columns[0].map((x) => x.id)).toEqual(["backlog-low", "backlog-urgent"]);
  });
});

describe("dueInRange", () => {
  const at = (y: number, m: number, d: number, h = 0, min = 0) =>
    Math.floor(new Date(y, m - 1, d, h, min).getTime() / 1000);

  it("names a real local day and refuses one that does not exist", () => {
    expect(dayStartSec("2026-11-01")).toBe(at(2026, 11, 1));
    for (const bad of ["2026-02-30", "2026-13-01", "2026-11-1", "20261101", "", "2026-11-01T00:00"])
      expect(dayStartSec(bad), bad).toBeNull();
  });

  it("holds both end days whole and nothing either side of them", () => {
    expect(dueInRange(at(2026, 11, 1, 0, 0), "2026-11-01", "2026-11-30")).toBe(true);
    expect(dueInRange(at(2026, 11, 30, 23, 59), "2026-11-01", "2026-11-30")).toBe(true);
    expect(dueInRange(at(2026, 10, 31, 23, 59), "2026-11-01", "2026-11-30")).toBe(false);
    expect(dueInRange(at(2026, 12, 1, 0, 0), "2026-11-01", "2026-11-30")).toBe(false);
  });

  it('opens an end with "", and puts a task with no due time in no range', () => {
    expect(dueInRange(at(2026, 5, 5), "", "2026-11-30")).toBe(true);
    expect(dueInRange(at(2027, 5, 5), "2026-11-01", "")).toBe(true);
    expect(dueInRange(at(2027, 5, 5), "", "")).toBe(true);
    for (const none of [null, undefined, 0, -5, Number.NaN])
      expect(dueInRange(none, "", ""), String(none)).toBe(false);
  });

  it("matches nothing, not everything, for a bound that is not a day", () => {
    expect(dueInRange(at(2026, 11, 15), "soon", "")).toBe(false);
    expect(dueInRange(at(2026, 11, 15), "", "2026-02-30")).toBe(false);
  });
});
