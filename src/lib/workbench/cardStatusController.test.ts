import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import { BUSY_GRACE_MS } from "./busyGrace";
import { WorkbenchError } from "./client";
import {
  createCardStatusController,
  readinessBadgeState,
  RETRY_CHECKS_LABEL,
  sameReadiness,
  type CardStatusControllerDeps,
} from "./cardStatusController";
import type { CardLineage } from "./lineage";
import type { ReadinessCheck, TaskReadiness } from "./readiness";
import type { CardVerdict } from "./verification";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeReadiness(id: string, over: Partial<TaskReadiness> = {}): ReadinessCheck {
  return {
    ok: true,
    readiness: {
      id,
      ready: true,
      ready_with_subtasks: true,
      readiness_reason: "ready",
      blocked_by: [],
      blocking: [],
      open_subtasks: [],
      open_subtask_count: 0,
      total_subtask_count: 0,
      ...over,
    },
  };
}

const lineageOf = (parent: string | null, total = 0, done = 0): CardLineage => ({
  parent_item_id: parent,
  children: { total, done },
});

const verdictOf = (state: CardVerdict["state"], stale = false): CardVerdict => ({ state, stale });

const busyError = () => new WorkbenchError("busy", "Task storage is busy");

function setup(overrides: Partial<CardStatusControllerDeps> = {}) {
  let now = 1_000_000;
  const readVerdicts = overrides.readVerdicts ?? vi.fn(async (ids: readonly string[]) =>
    new Map<string, CardVerdict>(ids.map((id) => [id, verdictOf("passed")])),
  );
  const readLineage = overrides.readLineage ?? vi.fn(async (ids: readonly string[]) =>
    new Map<string, CardLineage>(ids.map((id) => [id, lineageOf(null, 2, 1)])),
  );
  const readReadiness = overrides.readReadiness ?? vi.fn(async (ids: readonly string[]) =>
    new Map<string, ReadinessCheck>(ids.map((id) => [id, makeReadiness(id)])),
  );
  const onHeld = overrides.onHeld ?? vi.fn();
  const controller = createCardStatusController({
    readVerdicts,
    readLineage,
    readReadiness,
    clock: overrides.clock ?? (() => now),
    onHeld,
  });
  return {
    controller,
    readVerdicts,
    readLineage,
    readReadiness,
    onHeld,
    advance: (ms: number) => { now += ms; },
    now: () => now,
    snapshot: () => get(controller),
  };
}

describe("createCardStatusController", () => {
  it("fetches deduplicated card IDs across verdicts, lineage, and readiness on initial sync", async () => {
    const { controller, readVerdicts, readLineage, readReadiness, snapshot } = setup();
    controller.sync({ ids: ["t1", "t2", "t1", ""], generation: 1, boardKey: "global" });
    await controller.waitForPending();

    expect(readVerdicts).toHaveBeenCalledTimes(1);
    expect(readVerdicts).toHaveBeenCalledWith(["t1", "t2"]);
    expect(readLineage).toHaveBeenCalledWith(["t1", "t2"]);
    expect(readReadiness).toHaveBeenCalledWith(["t1", "t2"]);

    const state = snapshot();
    expect(state.verdicts.get("t1")).toEqual(verdictOf("passed"));
    expect(state.lineage.get("t2")).toEqual(lineageOf(null, 2, 1));
    expect(state.readiness.get("t1")).toEqual(makeReadiness("t1"));
    expect(state.verdictError).toBe("");
    expect(state.lineageError).toBe("");
    expect(state.readinessError).toBe("");
  });

  it("delta-fetches only newly appended card IDs within the same board generation", async () => {
    const { controller, readVerdicts, readLineage, readReadiness, snapshot } = setup();
    controller.sync({ ids: ["t1", "t2"], generation: 1, boardKey: "search:foo" });
    await controller.waitForPending();

    // Appending a second page (fillRest / loadMoreCandidates) keeps the same generation.
    controller.sync({ ids: ["t1", "t2", "t3", "t4"], generation: 1, boardKey: "search:foo" });
    await controller.waitForPending();

    expect(readVerdicts).toHaveBeenCalledTimes(2);
    expect(readVerdicts).toHaveBeenNthCalledWith(1, ["t1", "t2"]);
    expect(readVerdicts).toHaveBeenNthCalledWith(2, ["t3", "t4"]);
    expect(readLineage).toHaveBeenNthCalledWith(2, ["t3", "t4"]);
    expect(readReadiness).toHaveBeenNthCalledWith(2, ["t3", "t4"]);

    const state = snapshot();
    expect([...state.verdicts.keys()].sort()).toEqual(["t1", "t2", "t3", "t4"]);
    expect([...state.lineage.keys()].sort()).toEqual(["t1", "t2", "t3", "t4"]);
    expect([...state.readiness.keys()].sort()).toEqual(["t1", "t2", "t3", "t4"]);

    // Syncing again with the exact same IDs and generation issues zero extra reads.
    controller.sync({ ids: ["t1", "t2", "t3", "t4"], generation: 1, boardKey: "search:foo" });
    await controller.waitForPending();
    expect(readVerdicts).toHaveBeenCalledTimes(2);
  });

  it("merges out-of-order full and delta responses without dropping newly appended cards", async () => {
    const fullVerdicts = deferred<ReadonlyMap<string, CardVerdict>>();
    const deltaVerdicts = deferred<ReadonlyMap<string, CardVerdict>>();
    let call = 0;
    const { controller, snapshot } = setup({
      readVerdicts: vi.fn(() => (++call === 1 ? fullVerdicts.promise : deltaVerdicts.promise)),
    });

    // Generation 1 full load for t1, t2.
    controller.sync({ ids: ["t1", "t2"], generation: 1, boardKey: "global" });
    // Before full load lands, fillRest appends t3 in the same generation.
    controller.sync({ ids: ["t1", "t2", "t3"], generation: 1, boardKey: "global" });

    // Delta lands first!
    deltaVerdicts.resolve(new Map([["t3", verdictOf("failed")]]));
    await Promise.resolve();
    await Promise.resolve();
    expect(snapshot().verdicts.get("t3")).toEqual(verdictOf("failed"));

    // Full load lands second (with only t1 verified, t2 unverified).
    fullVerdicts.resolve(new Map([["t1", verdictOf("passed")]]));
    await controller.waitForPending();

    expect(snapshot().verdicts.get("t1")).toEqual(verdictOf("passed"));
    expect(snapshot().verdicts.has("t2")).toBe(false);
    expect(snapshot().verdicts.get("t3")).toEqual(verdictOf("failed"));
  });

  it("re-reads all loaded card IDs on a new generation or boardKey change", async () => {
    const { controller, readVerdicts, readLineage, readReadiness } = setup();
    controller.sync({ ids: ["t1", "t2"], generation: 1, boardKey: "global" });
    await controller.waitForPending();

    // Full refresh (same boardKey, new generation).
    controller.sync({ ids: ["t1", "t2"], generation: 2, boardKey: "global" });
    await controller.waitForPending();
    expect(readVerdicts).toHaveBeenCalledTimes(2);
    expect(readVerdicts).toHaveBeenLastCalledWith(["t1", "t2"]);
    expect(readLineage).toHaveBeenLastCalledWith(["t1", "t2"]);
    expect(readReadiness).toHaveBeenLastCalledWith(["t1", "t2"]);

    // Scope/search change (new boardKey).
    controller.sync({ ids: ["t2", "t3"], generation: 3, boardKey: "repo:1" });
    await controller.waitForPending();
    expect(readVerdicts).toHaveBeenCalledTimes(3);
    expect(readVerdicts).toHaveBeenLastCalledWith(["t2", "t3"]);
  });

  it("prunes cached entries immediately when cards leave columns", async () => {
    const { controller, readVerdicts, snapshot } = setup();
    controller.sync({ ids: ["t1", "t2", "t3"], generation: 1, boardKey: "global" });
    await controller.waitForPending();
    expect(snapshot().verdicts.size).toBe(3);

    // t2 and t3 leave columns within the same generation.
    controller.sync({ ids: ["t1"], generation: 1, boardKey: "global" });
    expect([...snapshot().verdicts.keys()]).toEqual(["t1"]);
    expect([...snapshot().lineage.keys()]).toEqual(["t1"]);
    expect([...snapshot().readiness.keys()]).toEqual(["t1"]);
    expect(readVerdicts).toHaveBeenCalledTimes(1);

    // Empty board clears maps and errors without making RPC calls.
    controller.sync({ ids: [], generation: 2, boardKey: "global" });
    expect(snapshot().verdicts.size).toBe(0);
    expect(snapshot().lineage.size).toBe(0);
    expect(snapshot().readiness.size).toBe(0);
    expect(readVerdicts).toHaveBeenCalledTimes(1);
  });

  it("discards stale responses after generation advance, cancel(), or dispose()", async () => {
    const slowVerdicts = deferred<ReadonlyMap<string, CardVerdict>>();
    const fastVerdicts = deferred<ReadonlyMap<string, CardVerdict>>();
    let calls = 0;
    const { controller, snapshot } = setup({
      readVerdicts: vi.fn(() => (++calls === 1 ? slowVerdicts.promise : fastVerdicts.promise)),
    });

    controller.sync({ ids: ["t1"], generation: 1, boardKey: "scope:a" });
    controller.sync({ ids: ["t1"], generation: 2, boardKey: "scope:b" });

    fastVerdicts.resolve(new Map([["t1", verdictOf("passed")]]));
    await Promise.resolve();
    await Promise.resolve();
    expect(snapshot().verdicts.get("t1")).toEqual(verdictOf("passed"));

    // Stale generation 1 resolves late with a different verdict — must be ignored.
    slowVerdicts.resolve(new Map([["t1", verdictOf("failed")]]));
    await controller.waitForPending();
    expect(snapshot().verdicts.get("t1")).toEqual(verdictOf("passed"));

    // cancel() invalidates an in-flight read.
    const canceled = deferred<ReadonlyMap<string, CardVerdict>>();
    const { controller: c2, snapshot: snap2 } = setup({
      readVerdicts: vi.fn(() => canceled.promise),
    });
    c2.sync({ ids: ["t1"], generation: 1, boardKey: "global" });
    c2.cancel();
    canceled.resolve(new Map([["t1", verdictOf("failed")]]));
    await c2.waitForPending();
    expect(snap2().verdicts.size).toBe(0);

    // dispose() ignores subsequent responses and syncs.
    const afterDispose = deferred<ReadonlyMap<string, CardVerdict>>();
    const { controller: c3, snapshot: snap3 } = setup({
      readVerdicts: vi.fn(() => afterDispose.promise),
    });
    c3.sync({ ids: ["t1"], generation: 1, boardKey: "global" });
    c3.dispose();
    afterDispose.resolve(new Map([["t1", verdictOf("passed")]]));
    await c3.waitForPending();
    expect(snap3().verdicts.size).toBe(0);
  });

  it("holds prior readiness, verdict, and lineage data during brief busy bursts and fails closed after busyGrace expires", async () => {
    let failReadiness = false;
    const { controller, onHeld, advance, now, snapshot } = setup({
      readReadiness: vi.fn(async (ids: readonly string[]) => {
        if (failReadiness) throw busyError();
        return new Map(ids.map((id) => [id, makeReadiness(id)]));
      }),
    });

    const firstReadAt = now();
    controller.sync({ ids: ["t1"], generation: 1, boardKey: "global" });
    await controller.waitForPending();
    expect(snapshot().readiness.get("t1")).toEqual(makeReadiness("t1"));
    expect(controller.hasHeld()).toBe(false);

    // First busy refusal: held via busyGrace, prior readiness kept, no error banner yet.
    failReadiness = true;
    controller.sync({ ids: ["t1"], generation: 2, boardKey: "global" });
    await controller.waitForPending();
    expect(controller.hasHeld()).toBe(true);
    expect(snapshot().held.readiness).toBe(firstReadAt);
    expect(snapshot().readiness.get("t1")).toEqual(makeReadiness("t1"));
    expect(snapshot().readinessError).toBe("");
    expect(onHeld).toHaveBeenCalledTimes(1);

    // Advance past BUSY_GRACE_MS and fail again: grace ends, readiness clears and error surfaces.
    advance(BUSY_GRACE_MS);
    controller.sync({ ids: ["t1"], generation: 3, boardKey: "global" });
    await controller.waitForPending();
    expect(controller.hasHeld()).toBe(false);
    expect(snapshot().held.readiness).toBeNull();
    expect(snapshot().readiness.size).toBe(0);
    expect(snapshot().readinessError).toContain("busy");
  });

  it("surfaces partial truncated readiness entries as unknown and retries only failed checks", async () => {
    let truncateT2 = true;
    const { controller, readVerdicts, readLineage, readReadiness, snapshot } = setup({
      readReadiness: vi.fn(async (ids: readonly string[]) => {
        const out = new Map<string, ReadinessCheck>();
        for (const id of ids) {
          if (id === "t2" && truncateT2) {
            out.set(id, { ok: false, error: "readiness batch response was truncated" });
          } else {
            out.set(id, makeReadiness(id));
          }
        }
        return out;
      }),
    });

    controller.sync({ ids: ["t1", "t2"], generation: 1, boardKey: "global" });
    await controller.waitForPending();

    const beforeRetry = snapshot();
    expect(beforeRetry.readiness.get("t1")).toEqual(makeReadiness("t1"));
    expect(beforeRetry.readiness.get("t2")).toEqual({
      ok: false,
      error: "readiness batch response was truncated",
    });
    expect(beforeRetry.readinessError).toBe("readiness batch response was truncated");
    expect(readinessBadgeState(beforeRetry.readiness.get("t1"), beforeRetry.readinessError)).toBeNull();
    expect(readinessBadgeState(beforeRetry.readiness.get("t2"), beforeRetry.readinessError)).toEqual({
      kind: "unknown",
      label: "Readiness unknown",
      title: "Couldn't verify task readiness: readiness batch response was truncated",
    });

    // Clicking Retry checks re-runs ONLY readiness for the failed card (t2), not verdicts or lineage.
    truncateT2 = false;
    await controller.retryFailed();

    expect(readVerdicts).toHaveBeenCalledTimes(1);
    expect(readLineage).toHaveBeenCalledTimes(1);
    expect(readReadiness).toHaveBeenCalledTimes(2);
    expect(readReadiness).toHaveBeenLastCalledWith(["t2"]);

    const afterRetry = snapshot();
    expect(afterRetry.readinessError).toBe("");
    expect(afterRetry.readiness.get("t2")).toEqual(makeReadiness("t2"));
    expect(readinessBadgeState(afterRetry.readiness.get("t2"), afterRetry.readinessError)).toBeNull();
  });

  it("retries only the failed channel when readiness throws and clears both error and unknown badges on recovery", async () => {
    let throwReadiness = true;
    const { controller, readVerdicts, readLineage, readReadiness, snapshot } = setup({
      readReadiness: vi.fn(async (ids: readonly string[]) => {
        if (throwReadiness) throw new WorkbenchError("store_error", "Readiness store offline");
        return new Map(ids.map((id) => [id, makeReadiness(id)]));
      }),
    });

    controller.sync({ ids: ["t1", "t2"], generation: 1, boardKey: "global" });
    await controller.waitForPending();

    expect(snapshot().readinessError).toContain("Readiness store offline");
    expect(readinessBadgeState(snapshot().readiness.get("t1"), snapshot().readinessError)).toEqual({
      kind: "unknown",
      label: "Readiness unknown",
      title: "Couldn't verify task readiness: Readiness store offline",
    });

    throwReadiness = false;
    await controller.retryFailed();

    expect(readVerdicts).toHaveBeenCalledTimes(1);
    expect(readLineage).toHaveBeenCalledTimes(1);
    expect(readReadiness).toHaveBeenCalledTimes(2);
    expect(readReadiness).toHaveBeenLastCalledWith(["t1", "t2"]);
    expect(snapshot().readinessError).toBe("");
    expect(readinessBadgeState(snapshot().readiness.get("t1"), snapshot().readinessError)).toBeNull();
  });
});

describe("readinessBadgeState and helpers", () => {
  it("never shows Readiness unknown while an initial readiness fetch is still in flight", () => {
    expect(readinessBadgeState(undefined, "")).toBeNull();
  });

  it("renders blocked and open-subtask badges when readiness check succeeds and task is not ready", () => {
    const blocked = makeReadiness("t1", {
      ready: false,
      readiness_reason: "blocked_by_tasks",
      blocked_by: [{ id: "t0", title: "Root task", status: "in_progress" }],
    });
    expect(readinessBadgeState(blocked, "")).toEqual({
      kind: "blocked",
      label: "Blocked (1)",
      title: "Blocked by 1 task: Root task",
    });

    const subtasks = makeReadiness("t2", {
      ready: false,
      readiness_reason: "open_subtasks",
      open_subtask_count: 3,
      total_subtask_count: 4,
    });
    expect(readinessBadgeState(subtasks, "")).toEqual({
      kind: "blocked",
      label: "Subtasks (3)",
      title: "3 open subtasks",
    });
  });

  it("renders Readiness unknown when check.ok is false or readinessError is active", () => {
    expect(readinessBadgeState({ ok: false, error: "truncated" }, "")).toEqual({
      kind: "unknown",
      label: "Readiness unknown",
      title: "Couldn't verify task readiness: truncated",
    });
    expect(readinessBadgeState(undefined, "Store timed out")).toEqual({
      kind: "unknown",
      label: "Readiness unknown",
      title: "Couldn't verify task readiness: Store timed out",
    });
  });

  it("exports the Retry checks button label and compares readiness maps by value", () => {
    expect(RETRY_CHECKS_LABEL).toBe("Retry checks");
    const a = new Map<string, ReadinessCheck>([["t1", makeReadiness("t1")]]);
    const b = new Map<string, ReadinessCheck>([["t1", makeReadiness("t1")]]);
    const c = new Map<string, ReadinessCheck>([["t1", { ok: false, error: "missing" }]]);
    expect(sameReadiness(a, b)).toBe(true);
    expect(sameReadiness(a, c)).toBe(false);
  });
});
