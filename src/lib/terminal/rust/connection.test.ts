// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FromWorker, ToWorker } from "./protocol";
import { SLOW_STEPS, START_STEPS, STUCK_STEPS, WATCH_STEP_MS } from "./answerWatch";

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

  /** The last says whether the engine cannot run in this window at all. */
  const ends: [string, () => void, (worker: FakeWorker | undefined) => void, RegExp, boolean][] = [
    ["hangs in the middle of its work", () => {}, () => { FakeWorker.answers = () => {}; }, new RegExp(`did not answer for ${STUCK_STEPS} seconds`), false],
    ["never starts", () => { FakeWorker.answers = () => {}; }, () => {}, new RegExp(`did not answer for ${START_STEPS} seconds`), true],
    ["crashes", () => {}, (worker) => worker?.onerror?.({ message: "out of memory" }), /out of memory/, false],
    ["traps in its module", () => {}, (worker) => worker?.say({ t: "failed", id: null, reason: "RuntimeError: unreachable", alive: false }), /unreachable/, false],
    ["may not compile its module", () => { FakeWorker.answers = (worker) => worker.say({ t: "failed", id: null, reason: "CompileError: blocked by Content Security Policy", alive: false }); }, () => {}, /Content Security Policy/, true],
    ["cannot be made", () => { vi.stubGlobal("Worker", class { constructor() { throw new Error("no workers here"); } }); }, () => {}, /no workers here/, true],
  ];
  it.each(ends)("is given up for every terminal it draws, once, with the reason, when it %s", async (_name, before, then, reason, forGood) => {
    before();
    const { port, refusal, failures } = await fresh();
    port.post(clear(1));
    port.post(clear(2));
    then(FakeWorker.made[0]);
    port.post(clear(1));
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    for (const failed of failures()) expect(failed).toEqual([expect.objectContaining({ alive: false, reason: expect.stringMatching(reason) })]);
    expect(FakeWorker.made.every((worker) => worker.terminated)).toBe(true);
    // A terminal that opens now gets a worker of its own, unless none will ever run here: then it is told.
    FakeWorker.answers = healthy;
    const late: FromWorker[] = [];
    port.listen(3, (message) => late.push(message));
    port.post(clear(3));
    await vi.advanceTimersByTimeAsync(0);
    if (forGood) expect(refusal()).toMatch(reason); else expect(refusal()).toBeNull();
    expect(late).toEqual(forGood ? [expect.objectContaining({ t: "failed", id: 3, alive: false })] : []);
    expect(FakeWorker.made.filter((worker) => !worker.terminated)).toHaveLength(forGood ? 0 : 1);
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

  it("never take the place of a closed one: WebKit goes on counting its context", async () => {
    const { port, open, got } = await many(4);
    port.post(close(2));
    open(5);
    port.post(clear(3));
    // Whatever is still posted for the closed one goes nowhere.
    port.post(clear(2));
    expect(got()).toEqual([[1, 2, 3, 4, 3], [5]]);
  });

  it("do not collect workers when they are opened and closed all day: one ends with its last terminal once its places are used up", async () => {
    const { port, open } = await many(3);
    const running = () => FakeWorker.made.filter((worker) => !worker.terminated).length;
    let most = 0;
    for (let id = 4; id < 100; id += 1) { open(id); most = Math.max(most, running()); port.post(close(id)); }
    // The first one is kept by the three that stay open.
    expect([most, running()]).toEqual([2, 2]);
    for (const id of [1, 2, 3]) port.post(close(id));
    expect(running()).toBe(1);
    // The one that is left has places, and the next terminal need not wait for another to start.
    const started = FakeWorker.made.length;
    open(100);
    expect(FakeWorker.made).toHaveLength(started);
  });

  it("keep their worker while one of them hands its screen over", async () => {
    const { port } = await many(4);
    for (const id of [1, 2, 3]) port.post(close(id));
    expect(FakeWorker.made[0].terminated).toBe(false);
    port.post(close(4));
    expect(FakeWorker.made[0].terminated).toBe(true);
  });

  it("go on when another worker ends, and one opened afterwards gets a new worker", async () => {
    const { open, port, got, failed, refusal } = await many(6);
    FakeWorker.made[0].onerror?.({ message: "out of memory" });
    expect(failed()).toEqual([1, 2, 3, 4]);
    port.post(clear(5));
    for (const id of [7, 8, 9]) open(id);
    await vi.advanceTimersByTimeAsync(0);
    expect(got()).toEqual([[1, 2, 3, 4], [5, 6, 5, 7, 8], [9]]);
    expect([failed(), refusal()]).toEqual([[1, 2, 3, 4], null]);
  });

  it("get no place in a worker that is silent, and its places again once it answers", async () => {
    const { open, port, got, failed } = await many(2);
    const answers = FakeWorker.answers;
    // The first one is in the middle of something; what it is sent is not read.
    FakeWorker.answers = (worker, message) => { if (worker !== FakeWorker.made[0]) answers(worker, message); };
    port.post(clear(1));
    await vi.advanceTimersByTimeAsync((SLOW_STEPS + 2) * WATCH_STEP_MS);
    open(3);
    open(4);
    expect(got()).toEqual([[1, 2], [3, 4]]);
    FakeWorker.answers = answers;
    FakeWorker.made[0].say({ t: "pong", id: null });
    open(5);
    expect(got()).toEqual([[1, 2, 5], [3, 4]]);
    expect(failed()).toEqual([]);
  });

  it("share a worker that is still starting, also one that takes long", async () => {
    const { open, failed } = await many(0);
    FakeWorker.answers = () => {};
    open(1);
    open(2);
    // As long as a start may take.
    await vi.advanceTimersByTimeAsync((START_STEPS - 1) * WATCH_STEP_MS);
    open(3);
    open(4);
    expect(FakeWorker.made).toHaveLength(1);
    FakeWorker.answers = healthy;
    // Up at last, it reads what has been waiting: the question too.
    FakeWorker.made[0].say({ t: "ready" });
    FakeWorker.made[0].say({ t: "pong", id: null });
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    expect([FakeWorker.made.length, failed()]).toEqual([1, []]);
  });

  it("are told, and only they, when a further worker does not start; the next one gets another", async () => {
    const { open, failed, refusal } = await many(4);
    const answers = FakeWorker.answers;
    FakeWorker.answers = (worker, message) => { if (worker === FakeWorker.made[0]) answers(worker, message); };
    open(5);
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    expect([failed(), refusal()]).toEqual([[5], null]);
    FakeWorker.answers = answers;
    open(6);
    await vi.advanceTimersByTimeAsync(TOO_LONG);
    expect([failed(), FakeWorker.made.map((worker) => worker.terminated)]).toEqual([[5], [false, true, false]]);
  });

  it("get no more workers after three that failed", async () => {
    const { open, failed, refusal } = await many(1);
    for (const id of [2, 3]) {
      FakeWorker.made.at(-1)!.onerror?.({ message: "out of memory" });
      expect(refusal()).toBeNull();
      open(id);
    }
    FakeWorker.made.at(-1)!.onerror?.({ message: "out of memory again" });
    expect(refusal()).toMatch(/out of memory again/);
    open(4);
    await vi.advanceTimersByTimeAsync(0);
    expect(failed()).toEqual([1, 2, 3, 4]);
    expect(FakeWorker.made).toHaveLength(3);
  });

  it("are given up by the reader only where nothing answers", async () => {
    const { giveUp, failed } = await many(6);
    giveUp(5);
    expect(failed()).toEqual([5, 6]);
  });
});

describe("a web view", () => {
  /** What it answers when asked for a context that must not be drawn by the processor, and for any. */
  const refusalWhere = async (strict: boolean, any: boolean) => {
    vi.stubGlobal("OffscreenCanvas", class { getContext(_: string, options?: WebGLContextAttributes) { return (options?.failIfMajorPerformanceCaveat ? strict : any) ? { getExtension: () => null } : null; } });
    return (await fresh()).refusal();
  };

  it("runs the engine with a graphics card only, and says what is missing", async () => {
    expect(await refusalWhere(true, true)).toBeNull();
    expect(await refusalWhere(false, true)).toMatch(/without a graphics card/);
    expect(await refusalWhere(false, false)).toMatch(/cannot draw with WebGL/);
  });
});
