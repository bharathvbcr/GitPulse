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
    giveUp();
    giveUp();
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
