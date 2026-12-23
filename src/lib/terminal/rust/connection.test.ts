// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FromWorker, ToWorker } from "./protocol";
import { START_STEPS, STUCK_STEPS, WATCH_STEP_MS } from "./answerWatch";

/** What the page sees of a worker. `answers` is how this one treats a message. */
class FakeWorker {
  static made: FakeWorker[] = [];
  static answers: (worker: FakeWorker, message: ToWorker) => void = () => {};
  onmessage: ((event: { data: FromWorker }) => void) | null = null;
  onerror: ((event: { message: string }) => void) | null = null;
  terminated = false;
  constructor() { FakeWorker.made.push(this); }
  postMessage(message: ToWorker) { FakeWorker.answers(this, message); }
  terminate() { this.terminated = true; }
  say(data: FromWorker) { this.onmessage?.({ data }); }
}

const healthy = (worker: FakeWorker, message: ToWorker) => { if (message.t === "ping") worker.say({ t: "pong", id: null }); };
const clear = (id: number) => ({ t: "clear", id }) as ToWorker;
const close = (id: number) => ({ t: "close", id }) as ToWorker;
/** Longer than the watch needs from any point: one pause, then a full run of silent checks. */
const TOO_LONG = (STUCK_STEPS + 2) * WATCH_STEP_MS;

let hidden = false;
async function fresh() {
  vi.resetModules();
  const { terminalPort, rustTerminalRefusal, giveUpRustEngine } = await import("./connection");
  const heard = new Map<number, FromWorker[]>([[1, []], [2, []]]);
  for (const [id, list] of heard) terminalPort.listen(id, (message) => list.push(message));
  const failures = () => [...heard.values()].map((list) => list.filter((message) => message.t === "failed"));
  const slow = () => [...heard.values()].map((list) => list.flatMap((message) => (message.t === "slow" ? [message.slow] : [])));
  return { port: terminalPort, refusal: rustTerminalRefusal, giveUp: giveUpRustEngine, failures, slow };
}

beforeEach(() => {
  vi.useFakeTimers();
  hidden = false;
  FakeWorker.made = [];
  FakeWorker.answers = healthy;
  vi.stubGlobal("Worker", FakeWorker);
  vi.stubGlobal("OffscreenCanvas", class { getContext() { return { getExtension: () => null }; } });
  vi.stubGlobal("HTMLCanvasElement", class { transferControlToOffscreen() {} });
  vi.stubGlobal("document", { get hidden() { return hidden; } });
  vi.stubGlobal("requestAnimationFrame", (run: () => void) => setTimeout(run, 16));
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

describe("the terminals' worker", () => {
  it("is shared, and stays while it answers", async () => {
    const { port, refusal, failures } = await fresh();
    for (let i = 0; i < 20; i++) { port.post(clear(1 + (i % 2))); await vi.advanceTimersByTimeAsync(WATCH_STEP_MS); }
    expect(FakeWorker.made).toHaveLength(1);
    expect(failures()).toEqual([[], []]);
    expect(refusal()).toBeNull();
  });

  const ends: [string, () => void, (worker: FakeWorker | undefined) => void, RegExp][] = [
    ["hangs in the middle of its work", () => {}, () => { FakeWorker.answers = () => {}; }, new RegExp(`did not answer for ${STUCK_STEPS} seconds`)],
    ["never starts", () => { FakeWorker.answers = () => {}; }, () => {}, new RegExp(`did not answer for ${START_STEPS} seconds`)],
    ["crashes", () => {}, (worker) => worker?.onerror?.({ message: "out of memory" }), /out of memory/],
    ["traps in its module", () => {}, (worker) => worker?.say({ t: "failed", id: null, reason: "RuntimeError: unreachable", alive: false }), /unreachable/],
    ["may not compile its module", () => { FakeWorker.answers = (worker) => worker.say({ t: "failed", id: null, reason: "CompileError: blocked by Content Security Policy", alive: false }); }, () => {}, /Content Security Policy/],
    ["cannot be made", () => { vi.stubGlobal("Worker", class { constructor() { throw new Error("no workers here"); } }); }, () => {}, /no workers here/],
  ];
  it.each(ends)("is given up for every terminal, once, with the reason, when it %s", async (_name, before, then, reason) => {
    before();
    const { port, refusal, failures } = await fresh();
    port.post(clear(1));
    port.post(clear(2));
    then(FakeWorker.made[0]);
    port.post(clear(1));
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    for (const failed of failures()) expect(failed).toEqual([expect.objectContaining({ alive: false, reason: expect.stringMatching(reason) })]);
    expect(refusal()).toMatch(reason);
    expect(FakeWorker.made.every((worker) => worker.terminated)).toBe(true);
    // A terminal that opens now is told too, and no second worker is tried.
    const late: FromWorker[] = [];
    port.listen(3, (message) => late.push(message));
    port.post(clear(3));
    await vi.advanceTimersByTimeAsync(0);
    expect(late).toEqual([expect.objectContaining({ t: "failed", id: 3, alive: false })]);
    expect(FakeWorker.made.length).toBeLessThanOrEqual(1);
  });

  it("tells every terminal when it falls silent and when it is back, and is given up at once if the reader says so", async () => {
    const { port, giveUp, failures, slow } = await fresh();
    port.post(clear(1));
    FakeWorker.answers = () => {};
    port.post(clear(1));
    await vi.advanceTimersByTimeAsync(6 * WATCH_STEP_MS);
    expect(slow()).toEqual([[true], [true]]);
    FakeWorker.made[0].say({ t: "pong", id: null });
    expect(slow()).toEqual([[true, false], [true, false]]);
    giveUp(1);
    giveUp(1);
    expect(failures().map((list) => list.length)).toEqual([1, 1]);
    // A worker that comes back late finds nobody: it is gone, and nothing it says is heard.
    expect(FakeWorker.made[0].terminated).toBe(true);
    expect(FakeWorker.made[0].onmessage).toBeNull();
  });

  it("is not blamed while the window is hidden", async () => {
    FakeWorker.answers = () => {};
    hidden = true;
    const { port, failures } = await fresh();
    port.post(clear(1));
    await vi.advanceTimersByTimeAsync(10 * TOO_LONG);
    expect(failures()).toEqual([[], []]);
    hidden = false;
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    expect(failures().map((list) => list.length)).toEqual([1, 1]);
  });
});

describe("more terminals than one worker can draw", () => {
  /** Opens terminals `1..count`; which worker got what, and what each terminal was told. */
  async function many(count: number) {
    vi.resetModules();
    const { terminalPort, giveUpRustEngine, rustTerminalRefusal } = await import("./connection");
    const got = new Map<FakeWorker, number[]>();
    FakeWorker.answers = (worker, message) => { healthy(worker, message); if (message.t === "clear") got.set(worker, [...(got.get(worker) ?? []), message.id]); };
    const told = new Map<number, string[]>();
    const open = (id: number) => { told.set(id, []); terminalPort.listen(id, (message) => { if (message.t === "failed") told.get(id)!.push(message.reason); }); terminalPort.post(clear(id)); };
    for (let id = 1; id <= count; id += 1) open(id);
    return { open, port: terminalPort, giveUp: giveUpRustEngine, refusal: rustTerminalRefusal, got: () => FakeWorker.made.map((worker) => got.get(worker) ?? []), failed: () => [...told].filter(([, list]) => list.length > 0).map(([id]) => id) };
  }

  it("are drawn by another one: no worker ever has a fifth, which would take the first one's picture away", async () => {
    const { got } = await many(9);
    expect(got()).toEqual([[1, 2, 3, 4], [5, 6, 7, 8], [9]]);
  });

  it("take the place of a closed one, and a terminal stays with its worker", async () => {
    const { port, open, got } = await many(5);
    port.post(close(2));
    open(6);
    port.post(clear(5));
    // Whatever is still posted for the closed one goes nowhere, and takes no place.
    port.post(clear(2));
    expect(got()).toEqual([[1, 2, 3, 4, 6], [5, 5]]);
  });

  it("leave one worker running when they are closed", async () => {
    const { port } = await many(9);
    for (let id = 9; id > 0; id -= 1) port.post(close(id));
    expect(FakeWorker.made.map((worker) => worker.terminated)).toEqual([false, true, true]);
  });

  it("go on when another worker ends; those opened afterwards are told", async () => {
    const { open, port, got, failed, refusal } = await many(6);
    FakeWorker.made[0].onerror?.({ message: "out of memory" });
    expect(failed()).toEqual([1, 2, 3, 4]);
    port.post(clear(5));
    expect(got()[1]).toEqual([5, 6, 5]);
    expect(refusal()).toMatch(/out of memory/);
    open(7);
    await vi.advanceTimersByTimeAsync(0);
    expect(failed()).toEqual([1, 2, 3, 4, 7]);
    expect(FakeWorker.made).toHaveLength(2);
  });

  it("are given up by the reader only where nothing answers", async () => {
    const { giveUp, failed } = await many(6);
    giveUp(5);
    expect(failed()).toEqual([5, 6]);
  });
});
