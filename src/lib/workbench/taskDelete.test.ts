import { describe, expect, it } from "vitest";
import { WorkbenchError } from "./client";
import { bounded } from "./taskActions";
import {
  classifyDeleteError,
  deleteAttempt,
  deleteConfirmCopy,
  displayTitle,
  isRevision,
  isTaskId,
  MAX_CONFIRM_TITLES,
  MAX_DELETE_BATCH,
  removeFromColumns,
  restoreSummary,
  restoreTasks,
  runBoundedSerial,
  uniqueDeletable,
  type DeletableTask,
} from "./taskDelete";
import type { Page, TaskCard } from "./client";

function task(over: Partial<DeletableTask> = {}): DeletableTask {
  return { id: "t1", revision: 2, title: "Keep E42", ...over };
}

function card(over: Partial<TaskCard> = {}): TaskCard {
  return {
    id: "t1",
    revision: 2,
    updated_at: 1,
    title: "Keep E42",
    kind: "bug",
    status: "ready",
    priority: 1,
    severity: null,
    owner: null,
    due_at: null,
    labels: [],
    repository_ids: ["r"],
    primary_repository_id: "r",
    home_workspace_id: null,
    position: 1,
    archived: false,
    completed_at: null,
    ...over,
  };
}

function page(items: TaskCard[], total = items.length): Page<TaskCard> {
  return {
    items,
    total,
    shown: items.length,
    has_more: total > items.length,
    next_cursor: total > items.length ? "c" : null,
  };
}

describe("displayTitle", () => {
  it("sanitizes empty, non-strings, control characters and oversize titles", () => {
    expect(displayTitle(null)).toBe("(untitled)");
    expect(displayTitle(12)).toBe("(untitled)");
    expect(displayTitle("   ")).toBe("(untitled)");
    expect(displayTitle("a\nb\tc")).toBe("a b c");
    expect(displayTitle("x".repeat(90)).endsWith("…")).toBe(true);
    expect(displayTitle("x".repeat(90), 8).length).toBe(8);
    expect(displayTitle("ok", Number.NaN)).toBe("ok");
  });
});

describe("uniqueDeletable", () => {
  it("keeps the first well-formed row and drops hostile duplicates", () => {
    expect(uniqueDeletable(null as unknown as DeletableTask[])).toEqual([]);
    expect(
      uniqueDeletable([
        { id: "", revision: 1, title: "x" },
        { id: "ok", revision: 0, title: "x" },
        { id: "ok", revision: 1.5, title: "x" },
        { id: "ok", revision: Number.NaN, title: "x" },
        { id: "a/b", revision: 1, title: "x" },
        { id: "ok", revision: 3, title: "first" },
        { id: "ok", revision: 9, title: "stale" },
        { id: "two", revision: 1, title: "\u0007boom" },
        undefined,
        4,
      ]),
    ).toEqual([
      { id: "ok", revision: 3, title: "first" },
      { id: "two", revision: 1, title: "boom" },
    ]);
  });
});

describe("confirm copy", () => {
  it("lists a capped title sample and tells the truth about restore", () => {
    const one = deleteConfirmCopy([task()]);
    expect(one.title).toContain("Keep E42");
    expect(one.confirmLabel).toBe("Delete task");
    expect(one.message).toContain("cannot be restored");
    expect(one.message).toContain("Manvi");

    const many = Array.from({ length: MAX_CONFIRM_TITLES + 5 }, (_, i) =>
      task({ id: `t${i}`, title: `T${i}` }),
    );
    const copy = deleteConfirmCopy(many);
    expect(copy.title).toContain(`${MAX_CONFIRM_TITLES + 5} tasks`);
    expect(copy.message).toContain("and 5 more");
    expect(copy.confirmLabel).toContain(String(MAX_CONFIRM_TITLES + 5));
    expect(deleteConfirmCopy([]).message).toMatch(/Nothing valid/);
  });
});

describe("deleteAttempt and error classification", () => {
  it("rejects malformed attempts rather than sending them", () => {
    expect(deleteAttempt(task(), "")).toBeNull();
    expect(deleteAttempt(task({ revision: 0 }), "r")).toBeNull();
    expect(deleteAttempt(task(), "ok")?.expected_revision).toBe(2);
  });

  it("classifies not_found as non-retryable and transport as retryable", () => {
    expect(classifyDeleteError(new WorkbenchError("not_found", "gone")).retryable).toBe(false);
    expect(classifyDeleteError(new WorkbenchError("revision_conflict", "stale")).retryable).toBe(
      false,
    );
    expect(classifyDeleteError(new WorkbenchError("transport_error", "down")).retryable).toBe(true);
    expect(classifyDeleteError("nope").retryable).toBe(true);
  });
});

describe("runBoundedSerial and restoreTasks", () => {
  it("caps the pass and preserves skip counts instead of pretending completeness", async () => {
    const items = [1, 2, 3, 4, 5];
    const result = await runBoundedSerial(
      items,
      async (n) => {
        if (n === 2) throw new Error("boom");
      },
      { limit: 3 },
    );
    expect(result.done).toEqual([1, 3]);
    expect(result.failed).toHaveLength(1);
    expect(result.skipped).toEqual([4, 5]);
  });

  it("retries a retryable failure once with the same attempt identity", async () => {
    const seen: string[] = [];
    let calls = 0;
    const result = await restoreTasks(
      [task()],
      async (attempt) => {
        seen.push(attempt.request_id);
        calls += 1;
        if (calls === 1) throw new WorkbenchError("transport_error", "lost");
      },
      { newID: () => "req-1" },
    );
    expect(seen).toEqual(["req-1", "req-1"]);
    expect(result.deleted).toEqual(["t1"]);
    expect(result.failed).toEqual([]);
  });

  it("counts invalid_state as already restored and surfaces revision conflicts", async () => {
    const live = await restoreTasks(
      [task()],
      async () => {
        throw new WorkbenchError("invalid_state", "already live");
      },
      { newID: () => "r" },
    );
    expect(live.deleted).toEqual(["t1"]);

    const conflict = await restoreTasks(
      [task()],
      async () => {
        throw new WorkbenchError("revision_conflict", "expected revision 2; current revision is 4");
      },
      { newID: () => "r" },
    );
    expect(conflict.deleted).toEqual([]);
    expect(conflict.failed[0]?.code).toBe("revision_conflict");
  });

  it("stops further work when cancelled mid-batch", async () => {
    let n = 0;
    const result = await restoreTasks(
      [task({ id: "a" }), task({ id: "b" }), task({ id: "c" })],
      async () => {
        n += 1;
      },
      { newID: () => `id-${n}`, cancelled: () => n >= 1 },
    );
    expect(result.deleted.length + result.failed.length).toBeLessThan(3);
  });

  it("times out a hung restore and classifies it retryable", async () => {
    const result = await restoreTasks([task()], () => new Promise(() => {}), {
      newID: () => "r",
      timeout: 20,
    });
    expect(result.deleted).toEqual([]);
    expect(result.failed[0]?.retryable).toBe(true);
    expect(result.failed[0]?.code).toBe("transport_error");
    await expect(
      bounded(new Promise(() => {}), 10, "Restore timed out. Try again to confirm its result."),
    ).rejects.toMatchObject({ code: "transport_error" });
  });
});

describe("removeFromColumns and summary", () => {
  it("drops matching cards and reduces totals without inventing replacements", () => {
    const columns = {
      ready: page([card(), card({ id: "t2" }), card({ id: "t3" })], 10),
      done: page([card({ id: "t9", status: "done" })]),
    };
    const next = removeFromColumns(columns, new Set(["t2", "missing"]));
    expect(next.ready?.items.map((item) => item.id)).toEqual(["t1", "t3"]);
    expect(next.ready?.total).toBe(9);
    expect(next.ready?.shown).toBe(2);
    expect(next.ready?.has_more).toBe(true);
    expect(next.done?.items).toHaveLength(1);
    expect(removeFromColumns(columns, new Set())).toBe(columns);
  });

  it("reports both sides of a partial restore batch", () => {
    expect(
      restoreSummary({ deleted: ["a"], failed: [], skipped: 0, attempted: 1, total: 1 }),
    ).toMatch(/Restored 1/);
    expect(
      restoreSummary({
        deleted: ["a", "b"],
        failed: [
          { id: "c", title: "C", code: "revision_conflict", message: "stale", retryable: false },
        ],
        skipped: 4,
        attempted: 3,
        total: 7,
      }),
    ).toMatch(/Held 4 more/);
    expect(restoreSummary({ deleted: [], failed: [], skipped: 0, attempted: 0, total: 0 })).toMatch(
      /Nothing/,
    );
  });
});

describe("identity guards", () => {
  it("rejects ids and revisions the store would refuse", () => {
    expect(isTaskId("ok_1-2")).toBe(true);
    expect(isTaskId("x".repeat(129))).toBe(false);
    expect(isTaskId("has space")).toBe(false);
    expect(isRevision(1)).toBe(true);
    expect(isRevision(0)).toBe(false);
    expect(isRevision(Number.POSITIVE_INFINITY)).toBe(false);
    expect(MAX_DELETE_BATCH).toBe(50);
  });
});

describe("restoreTasks and restoreSummary", () => {
  let n = 0;
  const newID = () => `rid-${++n}`;

  it("sends each restore at the revision its deletion produced, under the same cap as delete", async () => {
    const sent: { id: string; expected_revision: number; request_id: string }[] = [];
    const many = Array.from({ length: MAX_DELETE_BATCH + 3 }, (_, i) =>
      task({ id: `t${i}`, revision: 5 }),
    );
    const result = await restoreTasks(
      many,
      async (attempt) => {
        sent.push(attempt);
      },
      { newID },
    );
    expect(sent).toHaveLength(MAX_DELETE_BATCH);
    expect(sent[0]).toMatchObject({ id: "t0", expected_revision: 5 });
    expect(new Set(sent.map((attempt) => attempt.request_id)).size).toBe(MAX_DELETE_BATCH);
    expect(result).toMatchObject({ skipped: 3 });
    expect(restoreSummary(result)).toBe(
      `Restored ${MAX_DELETE_BATCH} tasks. Held 3 more — restore again to continue (cap ${MAX_DELETE_BATCH} per pass).`,
    );
  });

  it("counts a task the store says is already live as restored, and a conflict as a failure", async () => {
    const live = await restoreTasks(
      [task()],
      async () => {
        throw new WorkbenchError("invalid_state", "This task is not deleted.");
      },
      { newID },
    );
    expect(live.deleted).toEqual(["t1"]);
    expect(live.failed).toEqual([]);
    expect(restoreSummary(live)).toBe("Restored 1 task.");

    const changed = await restoreTasks(
      [task()],
      async () => {
        throw new WorkbenchError("conflict", "Task changed since it was deleted.");
      },
      { newID },
    );
    expect(changed.deleted).toEqual([]);
    expect(restoreSummary(changed)).toBe(
      "Couldn't restore “Keep E42” (conflict: Task changed since it was deleted.).",
    );

    const two = await restoreTasks(
      [task({ id: "a" }), task({ id: "b" })],
      async () => {
        throw new WorkbenchError("conflict", "changed");
      },
      { newID },
    );
    expect(restoreSummary(two)).toBe("2 failed (conflict: changed).");
  });

  it("names a hung restore as a restore, not a delete", async () => {
    const result = await restoreTasks([task()], () => new Promise<void>(() => {}), {
      newID,
      timeout: 10,
    });
    expect(result.failed[0]?.message).toBe("Restore timed out. Try again to confirm its result.");
  });

  it("says when nothing was restored", () => {
    expect(restoreSummary({ deleted: [], failed: [], skipped: 0, attempted: 0, total: 0 })).toBe(
      "Nothing was restored.",
    );
  });
});
