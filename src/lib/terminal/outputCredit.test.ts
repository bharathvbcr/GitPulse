// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  ACK_FLUSH_BACKSTOP_MS,
  ACK_FLUSH_THRESHOLD,
  ACK_REFUSED_UNRUN,
  ACK_RETRY_BASE_MS,
  ACK_RETRY_MAX_ATTEMPTS,
  ACK_RETRY_MAX_MS,
  createAckCoalescer,
  createOutputCredit,
  frameAckScheduler,
  MAX_TERMINAL_OUTPUT_CHUNK,
  OUTPUT_CREDIT_WINDOW,
  planTerminalOutput,
} from "./outputCredit";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const flowRs = readFileSync(join(repoRoot, "src-tauri", "src", "terminal", "flow.rs"), "utf8");

const open = { terminal: true, disposed: false };
const gone = { terminal: true, disposed: true };
const waiting = { terminal: false, disposed: false };

function chunk(n: number, fill = 1): Uint8Array {
  return new Uint8Array(n).fill(fill);
}

describe("terminal output credit", () => {
  it("matches the Rust output window", () => {
    const match = flowRs.match(/const OUTPUT_WINDOW:\s*usize\s*=\s*([^;]+);/);
    expect(match, "OUTPUT_WINDOW declaration not found").not.toBeNull();
    expect(OUTPUT_CREDIT_WINDOW).toBe(Function(`"use strict"; return (${match?.[1]});`)());
  });

  it("paints when the emulator is open and acknowledges that chunk once", () => {
    const credit = createOutputCredit();
    const decision = credit.accept(chunk(4), "native-a", open);
    expect(decision.action).toBe("paint");
    if (decision.action !== "paint") return;
    expect(decision.token.bytes).toHaveLength(4);
    expect(decision.token.release()).toBe(4);
    expect(decision.token.release()).toBe(0);
    expect(credit.pending()).toBe(0);
    expect(credit.releaseAll()).toEqual([]);
  });

  it("acknowledges immediately when the view is already gone, without painting", () => {
    const credit = createOutputCredit();
    expect(credit.accept(chunk(3), "native-a", gone)).toEqual({ action: "ack", sessionId: "native-a", bytes: 3 });
    expect(credit.pending()).toBe(0);
    expect(credit.flush()).toEqual([]);
  });

  it("holds output until an emulator exists, then paints the same bytes", () => {
    const credit = createOutputCredit();
    const bytes = chunk(8, 90);
    expect(credit.accept(bytes, "native-a", waiting).action).toBe("held");
    expect(credit.pending()).toBe(8);
    const tokens = credit.flush();
    expect(tokens).toHaveLength(1);
    expect(tokens[0].bytes).toBe(bytes);
    expect(tokens[0].release()).toBe(8);
    expect(credit.pending()).toBe(0);
  });

  it("does not acknowledge an empty chunk", () => {
    const credit = createOutputCredit();
    expect(credit.accept(new Uint8Array(), "native-a", open)).toEqual({ action: "ack", sessionId: "native-a", bytes: 0 });
    expect(credit.pending()).toBe(0);
  });

  it("releases a full window of unpainted output exactly once when the view never opens", () => {
    const credit = createOutputCredit();
    const piece = chunk(4096);
    const pieces = OUTPUT_CREDIT_WINDOW / piece.length;
    for (let i = 0; i < pieces; i++) {
      expect(credit.accept(piece, "native-a", waiting).action).toBe("held");
    }
    expect(credit.pending()).toBe(OUTPUT_CREDIT_WINDOW);
    const overflow = credit.accept(piece, "native-a", waiting);
    expect(overflow.action).toBe("overflow");
    if (overflow.action !== "overflow") return;
    expect(overflow.owed).toEqual([{ sessionId: "native-a", bytes: OUTPUT_CREDIT_WINDOW + piece.length }]);
    expect(credit.pending()).toBe(0);
    expect(credit.releaseAll()).toEqual([]);
  });

  it("keeps two sessions' credit apart and does not ack a released generation twice", () => {
    const credit = createOutputCredit();
    const first = credit.accept(chunk(2), "a", open);
    const second = credit.accept(chunk(5), "b", open);
    expect(first.action).toBe("paint");
    expect(second.action).toBe("paint");
    if (first.action !== "paint" || second.action !== "paint") return;
    expect(first.token.release()).toBe(2);
    const owed = credit.releaseAll();
    expect(owed).toEqual([{ sessionId: "b", bytes: 5 }]);
    expect(second.token.release()).toBe(0);
    expect(credit.pending()).toBe(0);
  });

  it("accounts for 10000 chunks with a single release of whatever is still outstanding", () => {
    const credit = createOutputCredit();
    const one = chunk(1);
    const tokens = [];
    for (let i = 0; i < 10000; i++) {
      const decision = credit.accept(one, i % 2 === 0 ? "a" : "b", open);
      expect(decision.action).toBe("paint");
      if (decision.action === "paint") tokens.push(decision.token);
    }
    let acked = 0;
    for (let i = 0; i < 5000; i++) acked += tokens[i].release();
    for (const item of credit.releaseAll()) acked += item.bytes;
    for (const token of tokens) acked += token.release();
    expect(acked).toBe(10000);
    expect(credit.pending()).toBe(0);
  });
});

describe("output message length", () => {
  const modRs = readFileSync(join(repoRoot, "src-tauri", "src", "terminal", "mod.rs"), "utf8");

  it("matches the Rust chunk size", () => {
    const match = modRs.match(/const OUTPUT_CHUNK_BYTES:\s*usize\s*=\s*(\d+)\s*;/);
    expect(match, "OUTPUT_CHUNK_BYTES declaration not found").not.toBeNull();
    expect(MAX_TERMINAL_OUTPUT_CHUNK).toBe(Number(match?.[1]));
  });

  it("holds eight messages of the largest size in the output window", () => {
    // The window is what lets the reader run ahead of the page's paint; fewer
    // than a few messages would make every message wait for the last one's ack.
    expect(OUTPUT_CREDIT_WINDOW / MAX_TERMINAL_OUTPUT_CHUNK).toBeGreaterThanOrEqual(8);
  });

  it("paints a message of any length up to the limit and owes exactly its length", () => {
    const credit = createOutputCredit();
    for (const length of [1, 4096, MAX_TERMINAL_OUTPUT_CHUNK]) {
      const plan = planTerminalOutput(credit, chunk(length, 66), "native-a", open);
      expect(plan.action).toBe("paint");
      if (plan.action !== "paint") return;
      expect(plan.token.bytes).toHaveLength(length);
      expect(plan.token.release()).toBe(length);
    }
    expect(credit.pending()).toBe(0);
  });

  // The defect: a message longer than the limit was dropped by the bus with the
  // credit Rust had reserved for it still outstanding, so the reader's window
  // stayed that much shorter until its stall timeout (and shed).
  it("repays an oversize message in full and does not paint it", () => {
    const credit = createOutputCredit();
    const length = MAX_TERMINAL_OUTPUT_CHUNK + 1;
    const plan = planTerminalOutput(credit, chunk(length), "native-a", open);
    expect(plan).toMatchObject({ action: "ack", bytes: length });
    if (plan.action !== "ack") return;
    expect(plan.failure).toContain("exceeded its limit");
    expect(credit.pending()).toBe(0);
    expect(credit.flush()).toEqual([]);
  });

  it("repays oversize messages whatever the state of the view, and only once each", () => {
    for (const view of [open, gone, waiting]) {
      const credit = createOutputCredit();
      let owed = 0;
      let sent = 0;
      for (let i = 0; i < 1000; i++) {
        const length = MAX_TERMINAL_OUTPUT_CHUNK + 1 + (i % 7);
        sent += length;
        const plan = planTerminalOutput(credit, chunk(length), i % 2 === 0 ? "a" : "b", view);
        expect(plan.action).toBe("ack");
        if (plan.action === "ack") owed += plan.bytes;
      }
      expect(owed).toBe(sent);
      expect(credit.pending()).toBe(0);
    }
  });

  it("acknowledges an empty message as zero and holds nothing for it", () => {
    const credit = createOutputCredit();
    expect(planTerminalOutput(credit, new Uint8Array(), "native-a", open)).toEqual({ action: "ack", bytes: 0, failure: null });
    expect(credit.pending()).toBe(0);
  });

  it("holds a message for an emulator that is not open yet, and releases it when one is", () => {
    const credit = createOutputCredit();
    expect(planTerminalOutput(credit, chunk(10), "native-a", waiting)).toEqual({ action: "held" });
    expect(credit.pending()).toBe(10);
    const tokens = credit.flush();
    expect(tokens).toHaveLength(1);
    expect(tokens[0].release()).toBe(10);
    expect(credit.pending()).toBe(0);
  });
});

describe("acknowledgement coalescing", () => {
  function harness() {
    const sent: Array<[string, number]> = [];
    const queued: Array<() => void> = [];
    let cancelled = 0;
    const acks = createAckCoalescer(
      (sessionId, bytes) => sent.push([sessionId, bytes]),
      (flush) => {
        queued.push(flush);
        return () => {
          cancelled += 1;
        };
      },
    );
    const frame = () => queued.splice(0).forEach((flush) => flush());
    return { acks, sent, frame, scheduled: () => queued.length, cancelled: () => cancelled };
  }

  it("sends one acknowledgement per session per frame for many chunks", () => {
    const h = harness();
    // Small chunks: ten of them stay under the flush threshold, which is what
    // makes them wait for the frame (ten maximum events would not).
    const small = 1024;
    for (let i = 0; i < 10; i++) h.acks.add("a", small);
    h.acks.add("b", 3);
    expect(h.sent, "nothing goes out before the frame").toEqual([]);
    expect(h.scheduled(), "one frame is asked for, not one per chunk").toBe(1);
    h.frame();
    expect(h.sent).toEqual([
      ["a", 10 * small],
      ["b", 3],
    ]);
    expect(h.acks.owed()).toBe(0);
  });

  it("ignores zero and negative counts and schedules nothing for them", () => {
    const h = harness();
    h.acks.add("a", 0);
    h.acks.add("a", -4);
    expect(h.scheduled()).toBe(0);
    h.acks.flush();
    expect(h.sent).toEqual([]);
  });

  it("sends at once when a session owes the threshold, well inside the window", () => {
    expect(ACK_FLUSH_THRESHOLD).toBeLessThanOrEqual(OUTPUT_CREDIT_WINDOW / 4);
    const h = harness();
    const chunks = ACK_FLUSH_THRESHOLD / MAX_TERMINAL_OUTPUT_CHUNK;
    for (let i = 0; i < chunks - 1; i++) h.acks.add("a", MAX_TERMINAL_OUTPUT_CHUNK);
    expect(h.sent).toEqual([]);
    h.acks.add("a", MAX_TERMINAL_OUTPUT_CHUNK);
    expect(h.sent).toEqual([["a", ACK_FLUSH_THRESHOLD]]);
    expect(h.cancelled(), "the pending frame is cancelled by the early send").toBe(1);
    expect(h.acks.owed()).toBe(0);
    // The stale frame firing anyway sends nothing twice.
    h.frame();
    expect(h.sent).toHaveLength(1);
  });

  it("never holds more than the threshold unsent, however long frames take", () => {
    const h = harness();
    let maxOwed = 0;
    let total = 0;
    for (let i = 0; i < 1000; i++) {
      h.acks.add(i % 3 === 0 ? "b" : "a", MAX_TERMINAL_OUTPUT_CHUNK);
      total += MAX_TERMINAL_OUTPUT_CHUNK;
      maxOwed = Math.max(maxOwed, h.acks.owed());
    }
    h.acks.flush();
    expect(maxOwed).toBeLessThan(2 * ACK_FLUSH_THRESHOLD);
    for (const [, bytes] of h.sent) expect(bytes).toBeLessThanOrEqual(ACK_FLUSH_THRESHOLD);
    expect(h.sent.reduce((sum, [, bytes]) => sum + bytes, 0), "no credit lost or doubled").toBe(total);
  });

  it("flushes synchronously on teardown, so released credit is not left behind", () => {
    const h = harness();
    const credit = createOutputCredit();
    const painted = credit.accept(chunk(100), "a", open);
    credit.accept(chunk(7), "a", waiting);
    if (painted.action !== "paint") throw new Error("expected paint");
    h.acks.add("a", painted.token.release());
    for (const owed of credit.releaseAll()) h.acks.add(owed.sessionId, owed.bytes);
    h.acks.flush();
    expect(h.sent).toEqual([["a", 107]]);
    expect(h.cancelled()).toBe(1);
    h.frame();
    expect(h.sent).toHaveLength(1);
  });

  it("schedules again after a frame has sent", () => {
    const h = harness();
    h.acks.add("a", 1);
    h.frame();
    h.acks.add("a", 2);
    expect(h.scheduled()).toBe(1);
    h.frame();
    expect(h.sent).toEqual([
      ["a", 1],
      ["a", 2],
    ]);
  });

  it("falls back to a timer when no animation frame comes (a hidden window)", () => {
    vi.useFakeTimers();
    try {
      const flush = vi.fn();
      const cancel = frameAckScheduler(flush);
      vi.advanceTimersByTime(ACK_FLUSH_BACKSTOP_MS - 1);
      expect(flush).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1);
      expect(flush).toHaveBeenCalledTimes(1);
      cancel();
      const never = vi.fn();
      frameAckScheduler(never)();
      vi.advanceTimersByTime(ACK_FLUSH_BACKSTOP_MS * 2);
      expect(never).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("acknowledgements that fail", () => {
  const FULL = "The terminal ack queue is full (256 waiting); try again in a moment";

  function harness() {
    const calls: Array<{ sessionId: string; bytes: number; resolve: () => void; reject: (error: unknown) => void }> = [];
    const frames: Array<() => void> = [];
    const timers: Array<{ run: () => void; delayMs: number; cancelled: boolean }> = [];
    const errors: Array<[string, unknown]> = [];
    const acks = createAckCoalescer(
      (sessionId, bytes) => new Promise<void>((resolve, reject) => { calls.push({ sessionId, bytes, resolve, reject }); }),
      (flush) => { frames.push(flush); return () => {}; },
      {
        onError: (sessionId, error) => errors.push([sessionId, error]),
        scheduleRetry(run, delayMs) {
          const timer = { run, delayMs, cancelled: false };
          timers.push(timer);
          return () => { timer.cancelled = true; };
        },
      },
    );
    const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
    const fire = (index: number) => { if (!timers[index].cancelled) timers[index].run(); };
    return { acks, calls, frames, timers, errors, settle, fire };
  }

  it("pins the refusal it sends again to the executor's own text", () => {
    const executorRs = readFileSync(join(repoRoot, "src-tauri", "src", "terminal", "executor.rs"), "utf8");
    expect(executorRs).toContain(`"The terminal {} ${ACK_REFUSED_UNRUN} ({} waiting); try again in a moment"`);
    expect(FULL).toContain(ACK_REFUSED_UNRUN);
  });

  it("owes the bytes again and sends them after a backoff when the pool refused the call unrun", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.calls[0].reject(FULL);
    await h.settle();
    expect(h.errors).toEqual([]);
    expect(h.acks.owed()).toBe(10);
    expect(h.timers.map((timer) => timer.delayMs)).toEqual([ACK_RETRY_BASE_MS]);
    // Credit released meanwhile waits out the same backoff and goes in the same call.
    const asked = h.frames.length;
    h.acks.add("a", 5);
    expect(h.frames, "no frame is asked for: the backoff sends it").toHaveLength(asked);
    h.fire(0);
    expect(h.calls.slice(1).map((call) => [call.sessionId, call.bytes])).toEqual([["a", 15]]);
    expect(h.acks.owed()).toBe(0);
    h.calls[1].resolve();
    await h.settle();
    expect(h.errors).toEqual([]);
  });

  it("does not hold another session's credit behind one session's backoff", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.calls[0].reject(FULL);
    await h.settle();
    h.acks.add("b", 3);
    h.frames.splice(0).forEach((flush) => flush());
    expect(h.calls.slice(1).map((call) => [call.sessionId, call.bytes])).toEqual([["b", 3]]);
    expect(h.acks.owed()).toBe(10);
  });

  it("backs off further each time, then reports once and stops", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    for (let attempt = 0; attempt < ACK_RETRY_MAX_ATTEMPTS; attempt++) {
      h.calls[attempt].reject(FULL);
      await h.settle();
      expect(h.errors).toEqual([]);
      h.fire(attempt);
    }
    expect(h.timers.map((timer) => timer.delayMs)).toEqual(
      Array.from({ length: ACK_RETRY_MAX_ATTEMPTS }, (_, i) => Math.min(ACK_RETRY_MAX_MS, ACK_RETRY_BASE_MS * 2 ** i)),
    );
    h.calls[ACK_RETRY_MAX_ATTEMPTS].reject(FULL);
    await h.settle();
    expect(h.errors).toEqual([["a", FULL]]);
    expect(h.timers).toHaveLength(ACK_RETRY_MAX_ATTEMPTS);
    expect(h.acks.owed()).toBe(0);
  });

  it("counts failures in a row: an answered acknowledgement starts the count again", async () => {
    const h = harness();
    for (let round = 0; round < ACK_RETRY_MAX_ATTEMPTS + 2; round++) {
      h.acks.add("a", 1);
      h.acks.flush();
      h.calls[h.calls.length - 1].reject(FULL);
      await h.settle();
      h.fire(h.timers.length - 1);
      h.calls[h.calls.length - 1].resolve();
      await h.settle();
    }
    expect(h.errors).toEqual([]);
    expect(h.timers.every((timer) => timer.delayMs === ACK_RETRY_BASE_MS)).toBe(true);
  });

  it("does not send again a failure that may have been applied: it is reported, once", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.calls[0].reject(new Error("cmd_terminal_ack did not answer"));
    await h.settle();
    expect(h.timers).toHaveLength(0);
    expect(h.acks.owed()).toBe(0);
    expect(h.errors).toHaveLength(1);
    h.acks.add("a", 4);
    h.acks.flush();
    h.calls[1].reject("Invalid terminal output acknowledgement");
    await h.settle();
    expect(h.timers).toHaveLength(0);
    expect(h.errors).toHaveLength(2);
  });

  it("says nothing and owes nothing for a session that is gone", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.acks.add("a", 2);
    h.calls[0].reject("Terminal session not found");
    await h.settle();
    expect(h.errors).toEqual([]);
    expect(h.timers).toHaveLength(0);
    expect(h.acks.owed()).toBe(0);
  });

  it("drop forgets a session's debt, its backoff, and the answer still on its way", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.calls[0].reject(FULL);
    await h.settle();
    h.acks.add("a", 1);
    h.acks.flush();
    h.acks.drop("a");
    expect(h.acks.owed()).toBe(0);
    h.calls[1].reject(FULL);
    await h.settle();
    expect(h.acks.owed()).toBe(0);
    expect(h.timers).toHaveLength(1);
    expect(h.errors).toEqual([]);
    await h.acks.answered();
  });

  it("flush sends what a backoff was holding, at once", async () => {
    const h = harness();
    h.acks.add("a", 10);
    h.acks.flush();
    h.calls[0].reject(FULL);
    await h.settle();
    h.acks.flush();
    expect(h.timers[0].cancelled).toBe(true);
    expect(h.calls.slice(1).map((call) => [call.sessionId, call.bytes])).toEqual([["a", 10]]);
  });

  it("answered waits for the sends in flight and for the ones owed again, and for nothing else", async () => {
    const h = harness();
    await h.acks.answered();
    h.acks.add("a", 10);
    h.acks.flush();
    let done = false;
    void h.acks.answered().then(() => { done = true; });
    h.calls[0].reject(FULL);
    await h.settle();
    expect(done, "a send waiting out its backoff is not answered").toBe(false);
    h.fire(0);
    await h.settle();
    expect(done).toBe(false);
    h.calls[1].resolve();
    await h.settle();
    expect(done).toBe(true);
    // A failure for good still answers: reattach must not wait on it for ever.
    h.acks.add("a", 1);
    h.acks.flush();
    const failed = h.acks.answered();
    h.calls[2].reject("denied");
    await failed;
    expect(h.errors).toEqual([["a", "denied"]]);
  });
});
