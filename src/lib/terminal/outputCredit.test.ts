import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  ACK_FLUSH_BACKSTOP_MS,
  ACK_FLUSH_THRESHOLD,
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
      (sessionId, bytes) => {
        sent.push([sessionId, bytes]);
      },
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

  async function flushMicrotasks() {
    for (let i = 0; i < 6; i++) await Promise.resolve();
  }

  function asyncHarness(
    sendImpl: (sessionId: string, bytes: number) => Promise<void>,
    options: { maxRetries?: number; baseRetryDelayMs?: number; maxRetryDelayMs?: number } = {},
  ) {
    const frames: Array<() => void> = [];
    const retries: Array<{ delayMs: number; run: () => void; cancelled: boolean }> = [];
    const errors: Array<[string, unknown]> = [];
    const acks = createAckCoalescer(
      sendImpl,
      (flush) => {
        frames.push(flush);
        return () => {};
      },
      {
        ...options,
        onError: (sessionId, err) => errors.push([sessionId, err]),
        scheduleRetry: (retry, delayMs) => {
          const entry = { delayMs, run: retry, cancelled: false };
          retries.push(entry);
          return () => {
            entry.cancelled = true;
          };
        },
      },
    );
    const frame = () => frames.splice(0).forEach((fn) => fn());
    const runNextRetry = () => {
      const next = retries.shift();
      if (next && !next.cancelled) next.run();
      return next;
    };
    return { acks, frame, retries, runNextRetry, errors };
  }

  it("re-queues owed bytes on transient rejection, coalesces during backoff, and succeeds on retry", async () => {
    const calls: Array<[string, number]> = [];
    let failCount = 2;
    const h = asyncHarness(async (sessionId, bytes) => {
      calls.push([sessionId, bytes]);
      if (failCount > 0) {
        failCount -= 1;
        throw new Error("Terminal host socket disconnected");
      }
    }, { maxRetries: 4, baseRetryDelayMs: 100, maxRetryDelayMs: 1000 });

    h.acks.add("a", 4096);
    h.frame();
    await flushMicrotasks();

    expect(calls).toEqual([["a", 4096]]);
    expect(h.acks.owed()).toBe(4096);
    expect(h.retries).toHaveLength(1);
    expect(h.retries[0].delayMs).toBe(100);
    expect(h.errors).toEqual([]);

    // Additional bytes arriving during backoff coalesce into the pending retry.
    h.acks.add("a", 1024);
    expect(h.acks.owed()).toBe(5120);
    h.frame();
    await flushMicrotasks();
    expect(calls).toHaveLength(1);

    // First retry fails transiently -> exponential backoff doubles to 200ms.
    h.runNextRetry();
    await flushMicrotasks();
    expect(calls).toEqual([["a", 4096], ["a", 5120]]);
    expect(h.acks.owed()).toBe(5120);
    expect(h.retries).toHaveLength(1);
    expect(h.retries[0].delayMs).toBe(200);
    expect(h.errors).toEqual([]);

    // Second retry succeeds -> owed drops to 0, no error reported.
    h.runNextRetry();
    await flushMicrotasks();
    expect(calls).toEqual([["a", 4096], ["a", 5120], ["a", 5120]]);
    expect(h.acks.owed()).toBe(0);
    expect(h.retries).toHaveLength(0);
    expect(h.errors).toEqual([]);
  });

  it("stops retrying after bounded attempts and reports via onError", async () => {
    const calls: Array<[string, number]> = [];
    const h = asyncHarness(async (sessionId, bytes) => {
      calls.push([sessionId, bytes]);
      throw new Error("The terminal ack queue is full");
    }, { maxRetries: 3, baseRetryDelayMs: 50, maxRetryDelayMs: 150 });

    h.acks.add("a", 2048);
    h.frame();
    await flushMicrotasks();

    const observedDelays: number[] = [];
    while (h.retries.length > 0) {
      const next = h.runNextRetry()!;
      observedDelays.push(next.delayMs);
      await flushMicrotasks();
    }

    expect(observedDelays).toEqual([50, 100, 150]);
    expect(calls).toHaveLength(4); // 1 initial + 3 bounded retries
    expect(h.acks.owed()).toBe(0);
    expect(h.errors).toHaveLength(1);
    expect(h.errors[0][0]).toBe("a");
    expect(String(h.errors[0][1])).toContain("queue is full");
  });

  it("keeps sessionIsGone rejections silent without retrying or calling onError", async () => {
    const calls: Array<[string, number]> = [];
    const h = asyncHarness(async (sessionId, bytes) => {
      calls.push([sessionId, bytes]);
      throw new Error("Terminal session 'a' not found");
    });

    h.acks.add("a", 1024);
    h.frame();
    await flushMicrotasks();

    expect(calls).toEqual([["a", 1024]]);
    expect(h.acks.owed()).toBe(0);
    expect(h.retries).toHaveLength(0);
    expect(h.errors).toEqual([]);
  });

  it("reports invalid credit rejections immediately without retrying", async () => {
    const calls: Array<[string, number]> = [];
    const h = asyncHarness(async (sessionId, bytes) => {
      calls.push([sessionId, bytes]);
      throw new Error("Invalid terminal output acknowledgement");
    });

    h.acks.add("a", 1024);
    h.frame();
    await flushMicrotasks();

    expect(calls).toEqual([["a", 1024]]);
    expect(h.retries).toHaveLength(0);
    expect(h.errors).toHaveLength(1);
    expect(String(h.errors[0][1])).toContain("Invalid terminal output acknowledgement");
  });

  it("drops pending retries and ignores late in-flight rejections on exit or detach", async () => {
    let rejectInFlight: ((err: Error) => void) | null = null;
    const calls: Array<[string, number]> = [];
    const h = asyncHarness((sessionId, bytes) => {
      calls.push([sessionId, bytes]);
      return new Promise<void>((_, reject) => {
        rejectInFlight = reject;
      });
    });

    h.acks.add("a", 4096);
    h.frame();
    expect(calls).toEqual([["a", 4096]]);

    // Session exits while the ack is still in flight.
    h.acks.drop("a");
    rejectInFlight!(new Error("host disconnected"));
    await flushMicrotasks();

    expect(h.acks.owed()).toBe(0);
    expect(h.retries).toHaveLength(0);
    expect(h.errors).toEqual([]);

    // Also verify a scheduled retry timer is cancelled when dropped.
    const h2 = asyncHarness(async () => {
      throw new Error("transient failure");
    });
    h2.acks.add("b", 512);
    h2.frame();
    await flushMicrotasks();
    expect(h2.retries).toHaveLength(1);
    h2.acks.drop("b");
    expect(h2.retries[0].cancelled).toBe(true);
    expect(h2.acks.owed()).toBe(0);
    h2.runNextRetry();
    await flushMicrotasks();
    expect(h2.errors).toEqual([]);
  });
});
