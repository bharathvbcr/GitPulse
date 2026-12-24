// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What passes between the page and its terminal worker while both are well; `connection.test.ts` has the ends. */
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { FromWorker, ToWorker } from "./protocol";

const made: { onmessage: ((event: { data: FromWorker }) => void) | null; got: ToWorker[] }[] = [];
let frames: (() => void)[] = [];
beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
  made.length = 0;
  frames = [];
  vi.stubGlobal("Worker", class { onmessage = null; onerror = null; got: ToWorker[] = []; constructor() { made.push(this); } postMessage(message: ToWorker) { this.got.push(message); } terminate() {} });
  vi.stubGlobal("document", { hidden: false });
  vi.stubGlobal("requestAnimationFrame", (run: () => void) => frames.push(run));
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

it("a beat the worker asks for is sent back in the page's next frame, not before", async () => {
  const { terminalPort } = await import("./connection");
  terminalPort.listen(1, () => {});
  terminalPort.post({ t: "clear", id: 1 });
  const [worker] = made;
  const beats = () => worker.got.filter((message) => message.t === "beat").length;
  worker.onmessage?.({ data: { t: "beat" } });
  expect([frames.length, beats()]).toEqual([1, 0]);
  frames[0]();
  expect(beats()).toBe(1);
});

it("each terminal hears its own messages, until it stops listening", async () => {
  const { terminalPort } = await import("./connection");
  const heard: Record<number, string[]> = { 1: [], 2: [] };
  const stop = terminalPort.listen(1, (message) => heard[1].push(message.t));
  terminalPort.listen(2, (message) => heard[2].push(message.t));
  terminalPort.post({ t: "clear", id: 1 });
  const say = (id: number) => made[0].onmessage?.({ data: { t: "title", id, title: "" } });
  say(1);
  stop();
  say(1);
  say(2);
  expect(heard).toEqual({ 1: ["title"], 2: ["title"] });
});
