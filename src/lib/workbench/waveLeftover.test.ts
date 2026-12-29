// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A wave left running, from the board to the merge: the real host adapter, loop
 * and card store over an in-memory board. Only the calls that leave the page
 * are stand-ins, and every one that starts, verifies, merges or writes is
 * counted.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";

const io = vi.hoisted(() => ({
  getRepository: vi.fn(), getTask: vi.fn(), getTaskRun: vi.fn(), listTasks: vi.fn(), prepareTaskRun: vi.fn(), putTask: vi.fn(), suggestTasks: vi.fn(),
  getVerification: vi.fn(), runVerification: vi.fn(), request: vi.fn(), startPreparedAttempt: vi.fn(), invoke: vi.fn(),
  mergeVerifiedAttempt: vi.fn(), mergeVerifiedAttemptBatch: vi.fn(),
}));
vi.mock("./client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./client")>()),
  getRepository: io.getRepository, getTask: io.getTask, getTaskRun: io.getTaskRun, listTasks: io.listTasks,
  prepareTaskRun: io.prepareTaskRun, putTask: io.putTask, suggestTasks: io.suggestTasks, request: io.request,
}));
vi.mock("./verification", () => ({ getVerification: io.getVerification, runVerification: io.runVerification }));
vi.mock("./taskTerminal", () => ({ startPreparedAttempt: io.startPreparedAttempt }));
vi.mock("../ipc/invoke", () => ({ invoke: io.invoke }));
// Automatic checks are allowed here; `waveChecks.test.ts` covers when they are not.
vi.mock("./autoVerify", () => ({ autoVerifyStatus: async () => ({ answer: true, state: "send", ask: false }) }));
vi.mock("./attemptWorktree", () => ({ mergeVerifiedAttempt: io.mergeVerifiedAttempt, mergeVerifiedAttemptBatch: io.mergeVerifiedAttemptBatch }));
vi.mock("./taskHandoff", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./taskHandoff")>()),
  checkoutCandidates: () => [], preferredCheckout: () => null, normalizeCheckout: () => "/repo",
}));

import { beginWave, currentWave, leftoverWave, resumeLeftover, stopLeftover, stopUnreadable } from "./waveHost";
import { waveRunning } from "./waveActivity";
import { decodeWave, encodeWave, waveLabel } from "./waveStore";
import type { WaveRecord } from "./waveLaunch";
import { WorkbenchError } from "./client";

const EFFECTS = ["prepareTaskRun", "startPreparedAttempt", "suggestTasks", "runVerification", "request", "putTask", "mergeVerifiedAttempt", "mergeVerifiedAttemptBatch"] as const;
const effects = () => EFFECTS.filter((name) => io[name].mock.calls.length > 0);
const THEN = "a".repeat(40), NOW = "b".repeat(40), TIP = "c".repeat(40);

interface Card { id: string; revision: number; title: string; status: string; labels: string[]; logs: string }
let cards: Map<string, Card>;
let verdict: { state: string; head: string };

/** One card with nothing but the mark: a wave whose only task was ready to merge, at an earlier commit. */
function leftRunning(over: Partial<WaveRecord> = {}): WaveRecord {
  const record: WaveRecord = {
    v: 1, id: "w", repositoryId: "repo-1", n: 1, batchesLeft: 0, batch: 1, state: "running", attempted: ["a"], note: "", seq: 3,
    members: [{ taskId: "a", title: "Card a", phase: "ready", runId: "run-a", requestId: "req-a", cwd: "/wt/a", head: THEN, detail: "", startedAt: 1 }],
    ...over,
  };
  cards = new Map([["a", { id: "a", revision: 1, title: "Card a", status: "review", labels: ["bug", waveLabel("w")], logs: `a trace\n${encodeWave(record)}` }]]);
  return record;
}

/** A new wave gets as far as asking for tasks; this board offers none, so it is done at once. */
async function startsNormally() {
  io.suggestTasks.mockResolvedValue({
    suggestions: [], blocked: [], candidates: 0, board: { scanned: 1, complete: true, unhydrated: 0 },
    excluded: { in_progress: 0, review: 0, duplicate: 0, blocked: 0, unread: 0, filtered: 0 }, verification: { checked: 1, unchecked: 0, failed: 0 },
  });
  const done = await (await beginWave({ repositoryId: "repo-1", n: 1, waves: 1 })).finished;
  expect(io.suggestTasks).toHaveBeenCalledTimes(1);
  expect(done).toMatchObject({ state: "done", note: "No further task is ready to start." });
}

beforeEach(() => {
  for (const mock of Object.values(io)) mock.mockReset();
  verdict = { state: "passed", head: NOW };
  io.getRepository.mockResolvedValue({ id: "repo-1", revision: 1 });
  io.listTasks.mockImplementation(async (_scope: unknown, status: string) => ({ items: [...cards.values()].filter((c) => c.status === status), has_more: false, next_cursor: null }));
  io.getTask.mockImplementation(async (id: string) => structuredClone(cards.get(id)));
  io.putTask.mockImplementation(async (input: Card & { expected_revision: number }) => {
    const card = cards.get(input.id)!;
    if (card.revision !== input.expected_revision) throw new Error("revision_conflict");
    cards.set(input.id, { ...card, labels: input.labels, logs: input.logs, revision: card.revision + 1 });
    return structuredClone(cards.get(input.id));
  });
  io.getTaskRun.mockResolvedValue({ id: "run-a", task_id: "a", state: "exited", exit_code: 0, cwd: "/wt/a", reason: "" });
  io.invoke.mockImplementation(async (command: string) => {
    if (command === "cmd_list_worktrees") return [{ path: "/repo", is_main: true, branch: "main", head: TIP, dirty_files: 0 }, { path: "/wt/a", is_main: false, branch: "gitpulse/a", head: NOW, dirty_files: 0 }];
    if (command === "cmd_repo_operation") return null;
    throw new Error(`unexpected ${command}`);
  });
  io.getVerification.mockImplementation(async () => ({ state: verdict.state, stale: false, record: { head: verdict.head } }));
  // The gate after the merge asks for a range; its verdict is for the merged checkout.
  io.request.mockImplementation(async () => { verdict = { state: "passed", head: TIP }; return {}; });
  io.mergeVerifiedAttempt.mockResolvedValue({ message: "Merged gitpulse/a into main.", beforeOid: THEN, afterOid: TIP });
});

describe("a wave left running, from the board to the merge", () => {
  it("starts nothing and merges nothing when the board is opened, however often", async () => {
    leftRunning();
    const before = structuredClone(cards.get("a"));
    for (let opened = 0; opened < 3; opened += 1) {
      const { left, complete } = await leftoverWave();
      expect(complete).toBe(true);
      expect(left!.members).toEqual([{ taskId: "a", title: "Card a", phase: "ready", branch: "gitpulse/a", head: NOW, note: "", read: true }]);
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    expect(effects()).toEqual([]);
    expect(io.invoke.mock.calls.every(([command]) => command === "cmd_list_worktrees")).toBe(true);
    expect(cards.get("a")).toEqual(before);
    // A wave that is only shown holds nothing back, the window's page included.
    expect(waveRunning()).toBe(false);
  });

  it("ends with Stop: the mark is gone, nothing ran, and the next look finds no wave", async () => {
    leftRunning();
    await stopLeftover((await leftoverWave()).left!);
    expect(effects()).toEqual(["putTask"]);
    const card = cards.get("a")!;
    expect(card.labels).toEqual(["bug"]);
    expect(card.logs.startsWith("a trace\n")).toBe(true);
    expect(decodeWave(card.logs)).toMatchObject({ state: "cancelled", members: [{ phase: "stopped" }] });
    expect(await leftoverWave()).toEqual({ left: null, unreadable: [], complete: true });
    expect(currentWave()).toBeNull();
  });

  it("shows a wave whose record is damaged as one that can only be stopped, and a new wave starts after that", async () => {
    leftRunning();
    const damaged = "[gitpulse-wave] {oops";
    cards.get("a")!.logs = `a trace\n${damaged}`;
    const found = await leftoverWave();
    expect(found).toEqual({ left: null, unreadable: [{ taskId: "a", title: "Card a", label: waveLabel("w") }], complete: true });
    await expect(beginWave({ repositoryId: "repo-1", n: 1, waves: 1 })).rejects.toThrow(/can't be read/);
    expect(effects()).toEqual([]);
    await stopUnreadable(found.unreadable);
    expect(effects()).toEqual(["putTask"]);
    expect(cards.get("a")).toMatchObject({ labels: ["bug"], logs: `a trace\n> ${damaged}` });
    await startsNormally();
  });

  it("starts a new wave normally beside a card that has only a wave's label", async () => {
    leftRunning();
    cards.get("a")!.logs = "a trace";
    expect(await leftoverWave()).toEqual({ left: null, unreadable: [], complete: true });
    await startsNormally();
    expect(cards.get("a")!.labels).toEqual(["bug", waveLabel("w")]);
  });

  it("shows a wave that comes back with a restored card, and starts nothing for it", async () => {
    leftRunning();
    const deleted = cards.get("a")!;
    cards.delete("a");
    expect(await leftoverWave()).toEqual({ left: null, unreadable: [], complete: true });
    cards.set("a", { ...deleted, revision: deleted.revision + 2 });
    const { left } = await leftoverWave();
    expect(left!.record.id).toBe("w");
    await expect(beginWave({ repositoryId: "repo-1", n: 1, waves: 1 })).rejects.toThrow(/Resume or stop it/);
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(effects()).toEqual([]);
    expect(currentWave()?.record().state).not.toBe("running");
  });

  it("is not shown by a look that a start overlapped: the wave runs here by then", async () => {
    leftRunning(); cards.get("a")!.labels = ["bug"]; cards.get("a")!.logs = "a trace";
    verdict = { state: "running", head: "" };
    // The look has read an empty board and waits; the wave is put on it, and resumed, before it goes on.
    let go = () => {};
    const held = new Promise<void>((resolve) => { go = resolve; });
    const read = io.listTasks.getMockImplementation()!;
    let first = true;
    io.listTasks.mockImplementation(async (...args: unknown[]) => { if (first) { first = false; await held; } return read(...args); });
    const looking = leftoverWave();
    leftRunning();
    const runner = await resumeLeftover((await leftoverWave()).left!);
    go();
    expect(await looking).toEqual({ left: null, unreadable: [], complete: true });
    await runner.cancel();
  });

  it("is not stopped from a second panel once it was resumed or is being resumed, and goes on", async () => {
    leftRunning(); verdict = { state: "running", head: "" };
    const inFirst = (await leftoverWave()).left!, inSecond = (await leftoverWave()).left!;
    const resuming = resumeLeftover(inFirst);
    await expect(stopLeftover(inSecond)).rejects.toThrow(/running or starting here/);
    const runner = await resuming;
    await expect(stopLeftover(inSecond)).rejects.toThrow(/running or starting here/);
    await expect(stopUnreadable([{ taskId: "a", title: "Card a", label: waveLabel("w") }])).rejects.toThrow(/running or starting here/);
    await expect(resumeLeftover(inSecond)).rejects.toThrow(/already running/);
    expect(runner.record().state).toBe("running");
    expect(cards.get("a")!.labels).toEqual(["bug", waveLabel("w")]);
    expect(decodeWave(cards.get("a")!.logs)!.state).toBe("running");
    expect((await leftoverWave()).left).toBeNull();
    await runner.cancel();
  });

  it("is not resumed at a commit or a branch that was not shown; the next look shows it", async () => {
    leftRunning();
    const { left } = await leftoverWave();
    const read = io.invoke.getMockImplementation()!;
    const LATER = "d".repeat(40);
    for (const moved of [{ branch: "gitpulse/a", head: LATER }, { branch: "other", head: NOW }]) {
      io.invoke.mockImplementation(async (command: string) => command === "cmd_list_worktrees"
        ? [{ path: "/repo", is_main: true, branch: "main", head: TIP, dirty_files: 0 }, { path: "/wt/a", is_main: false, dirty_files: 0, ...moved }] : read(command));
      await expect(resumeLeftover(left!)).rejects.toThrow(/changed after it was shown, so nothing was resumed/);
      expect((await leftoverWave()).left!.members[0]).toMatchObject(moved);
    }
    // Gone counts as changed too.
    io.invoke.mockImplementation(async (command: string) => (command === "cmd_list_worktrees" ? [] : read(command)));
    await expect(resumeLeftover(left!)).rejects.toThrow(/changed after it was shown/);
    expect(effects()).toEqual([]);
    expect(waveRunning()).toBe(false);
  });

  it("is not resumed while a run or the worktrees cannot be read, shown so or not; a run or worktree that is gone does not hold it", async () => {
    leftRunning();
    const seen = (await leftoverWave()).left!;
    const runs = io.getTaskRun.getMockImplementation()!, lists = io.invoke.getMockImplementation()!;
    const outages = {
      run: () => { io.getTaskRun.mockRejectedValue(new Error("the store is busy")); },
      worktrees: () => { io.invoke.mockImplementation(async (command: string) => { if (command === "cmd_list_worktrees") throw new Error("git is busy"); return lists(command); }); },
    };
    for (const [what, out] of Object.entries(outages)) {
      out();
      const { left } = await leftoverWave();
      expect(left!.members[0], what).toMatchObject({ head: null, read: false });
      // Unread both times, read only when shown, and read only on the click.
      await expect(resumeLeftover(left!), what).rejects.toThrow(/Not every branch of the wave could be read/);
      await expect(resumeLeftover(seen), what).rejects.toThrow(/Not every branch of the wave could be read/);
      io.getTaskRun.mockImplementation(runs); io.invoke.mockImplementation(lists);
      await expect(resumeLeftover(left!), what).rejects.toThrow(/Not every branch of the wave could be read/);
    }
    expect(effects()).toEqual([]);
    expect(waveRunning()).toBe(false);

    io.getTaskRun.mockRejectedValue(new WorkbenchError("not_found", "gone"));
    const gone = (await leftoverWave()).left!;
    expect(gone.members[0]).toMatchObject({ head: null, note: "No run of it is recorded.", read: true });
    expect((await (await resumeLeftover(gone)).finished).state).not.toBe("running");
    expect(io.mergeVerifiedAttempt).not.toHaveBeenCalled();
  });

  it("is resumed without an override of the preflight, also when it was started with one", async () => {
    leftRunning({ overridePreflight: true }); verdict = { state: "failed", head: NOW };
    const { left } = await leftoverWave();
    expect(left!.record).not.toHaveProperty("overridePreflight");
    const runner = await resumeLeftover(left!);
    expect(runner.record().overridePreflight).not.toBe(true);
    await runner.finished;
  });

  it("holds the task after Resume when the check that runs then does not pass at the current commit", async () => {
    // A pass for the commit in the record is not one for the commit the worktree is at.
    for (const now of [{ state: "failed", head: NOW }, { state: "passed", head: THEN }]) {
      leftRunning(); verdict = now;
      io.runVerification.mockClear();
      const done = await (await resumeLeftover((await leftoverWave()).left!)).finished;
      expect(io.runVerification.mock.calls).toEqual([["a"]]);
      expect(done).toMatchObject({ state: "done", members: [{ phase: "held" }] });
    }
    expect(io.mergeVerifiedAttempt).not.toHaveBeenCalled();
    expect(io.mergeVerifiedAttemptBatch).not.toHaveBeenCalled();
  });

  it("verifies again after Resume and merges the commit that was verified then, not the recorded one", async () => {
    leftRunning();
    const order: string[] = [];
    io.runVerification.mockImplementation(async () => { order.push("verify"); });
    io.mergeVerifiedAttempt.mockImplementation(async (_run: unknown, head: string) => { order.push(`merge ${head}`); return { message: "Merged gitpulse/a into main.", beforeOid: THEN, afterOid: TIP }; });
    const done = await (await resumeLeftover((await leftoverWave()).left!)).finished;
    expect(order).toEqual(["verify", `merge ${NOW}`]);
    expect(done).toMatchObject({ state: "done", members: [{ phase: "merged" }] });
    expect(cards.get("a")!.labels).toEqual(["bug"]);
    expect(io.prepareTaskRun).not.toHaveBeenCalled();
  });

  it("keeps the window's page only while it runs: not once it is done, stopped or failed", async () => {
    const endings = {
      done: async () => { verdict = { state: "failed", head: NOW }; },
      cancelled: async () => { await currentWave()!.cancel(); },
      // The board refuses the next write, so the wave cannot keep its state.
      failed: async () => { io.putTask.mockRejectedValue(new Error("the board is gone")); verdict = { state: "failed", head: NOW }; },
    } as const;
    for (const [state, end] of Object.entries(endings)) {
      leftRunning(); verdict = { state: "running", head: "" };
      const { left } = await leftoverWave();
      expect(waveRunning(), `${state}: shown`).toBe(false);
      vi.useFakeTimers();
      try {
        const runner = await resumeLeftover(left!);
        await vi.advanceTimersByTimeAsync(10);
        expect(runner.record().members[0].phase, state).toBe("verifying");
        expect(waveRunning(), `${state}: running`).toBe(true);
        await end();
        await vi.advanceTimersByTimeAsync(10_000);
        expect((await runner.finished).state).toBe(state);
        expect(waveRunning(), `${state}: ended`).toBe(false);
      } finally { vi.useRealTimers(); }
    }
  });
});
