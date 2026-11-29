import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  createRafWriteQueue,
  FRAME_WRITE_BACKSTOP_MS,
  FRAME_WRITE_BUDGET_BYTES,
  LEADING_WRITE_MAX_BYTES,
} from "./rafWriteQueue";

function rig(budgetBytes = FRAME_WRITE_BUDGET_BYTES) {
  let nextId = 1;
  const frames = new Map<number, () => void>();
  const timers = new Map<number, { ms: number; run: () => void }>();
  const writes: Array<{ bytes: Uint8Array; written: () => void }> = [];
  const errors: unknown[] = [];
  let shouldThrow: Error | null = null;

  const queue = createRafWriteQueue({
    budgetBytes,
    write(bytes, written) {
      if (shouldThrow) throw shouldThrow;
      writes.push({ bytes: bytes.slice(), written });
    },
    onError(error) {
      errors.push(error);
    },
    raf(cb) {
      const id = nextId++;
      frames.set(id, () => cb(0));
      return id;
    },
    caf(id) {
      frames.delete(id);
    },
    setTimer(run, ms) {
      const id = nextId++;
      timers.set(id, { ms, run });
      return id;
    },
    clearTimer(handle) {
      timers.delete(handle as number);
    },
  });

  return {
    queue,
    writes,
    errors,
    pendingFrames: () => frames.size,
    pendingTimers: () => timers.size,
    fireFrame() {
      for (const [id, run] of [...frames]) {
        frames.delete(id);
        run();
      }
    },
    fireTimers() {
      for (const [id, timer] of [...timers]) {
        timers.delete(id);
        timer.run();
      }
    },
    failNextWith(err: Error | null) {
      shouldThrow = err;
    },
  };
}

describe("rafWriteQueue", () => {
  it("coalesces multiple chunks inside one animation frame into a single write and settles every callback in order", () => {
    const r = rig();
    const order: string[] = [];
    r.queue.enqueue(Uint8Array.of(1, 2), () => order.push("a"));
    r.queue.enqueue(Uint8Array.of(3), () => order.push("b"));
    r.queue.enqueue(Uint8Array.of(4, 5, 6), () => order.push("c"));

    expect(r.writes.length).toBe(0);
    expect(r.pendingFrames()).toBe(1);
    expect(r.pendingTimers()).toBe(1);

    r.fireFrame();
    expect(r.writes.length).toBe(1);
    expect([...r.writes[0].bytes]).toEqual([1, 2, 3, 4, 5, 6]);
    expect(r.pendingTimers()).toBe(0);
    expect(order).toEqual([]);

    r.writes[0].written();
    expect(order).toEqual(["a", "b", "c"]);
  });

  it("passes a single chunk without copying its backing buffer", () => {
    let seen: Uint8Array | null = null;
    const frames: Array<() => void> = [];
    const queue = createRafWriteQueue({
      write(bytes, written) {
        seen = bytes;
        written();
      },
      raf(cb) {
        frames.push(() => cb(0));
        return frames.length;
      },
      caf() {},
      setTimer: () => 1,
      clearTimer() {},
    });
    const original = Uint8Array.of(9, 8, 7);
    let done = false;
    queue.enqueue(original, () => {
      done = true;
    });
    frames.shift()?.();
    expect(seen).toBe(original);
    expect(done).toBe(true);
  });

  it("caps one frame's merged write at budgetBytes on whole-chunk boundaries and schedules the next frame for the rest", () => {
    const r = rig(6);
    const settled: number[] = [];
    r.queue.enqueue(Uint8Array.of(1, 2, 3, 4), () => settled.push(1));
    r.queue.enqueue(Uint8Array.of(5, 6, 7, 8), () => settled.push(2));
    r.queue.enqueue(Uint8Array.of(9, 10), () => settled.push(3));
    r.queue.enqueue(Uint8Array.of(11), () => settled.push(4));

    // Frame 1: 4 bytes fits; adding chunk 2 (4 bytes -> 8 > 6) stops the batch.
    r.fireFrame();
    expect(r.writes.length).toBe(1);
    expect([...r.writes[0].bytes]).toEqual([1, 2, 3, 4]);
    r.writes[0].written();
    expect(settled).toEqual([1]);

    // Frame 2: chunk 2 (4 bytes) + chunk 3 (2 bytes) = 6 <= 6 fits; chunk 4 (7 > 6) waits.
    expect(r.pendingFrames()).toBe(1);
    r.fireFrame();
    expect(r.writes.length).toBe(2);
    expect([...r.writes[1].bytes]).toEqual([5, 6, 7, 8, 9, 10]);
    r.writes[1].written();
    expect(settled).toEqual([1, 2, 3]);

    // Frame 3: remaining chunk 4 drains cleanly.
    expect(r.pendingFrames()).toBe(1);
    r.fireFrame();
    expect(r.writes.length).toBe(3);
    expect([...r.writes[2].bytes]).toEqual([11]);
    r.writes[2].written();
    expect(settled).toEqual([1, 2, 3, 4]);
    expect(r.pendingFrames()).toBe(0);
  });

  it("flushes via the backstop timer when requestAnimationFrame does not fire in a hidden window", () => {
    const r = rig();
    let settled = false;
    r.queue.enqueue(Uint8Array.of(42), () => {
      settled = true;
    });
    expect(FRAME_WRITE_BACKSTOP_MS).toBeLessThanOrEqual(20);
    r.fireTimers();
    expect(r.pendingFrames()).toBe(0);
    expect(r.writes.length).toBe(1);
    r.writes[0].written();
    expect(settled).toBe(true);
  });

  it("flushSync drains every queued chunk immediately in order so reset/exit messages land behind prior output", () => {
    const r = rig(4);
    const settled: string[] = [];
    r.queue.enqueue(Uint8Array.of(1, 2, 3), () => settled.push("first"));
    r.queue.enqueue(Uint8Array.of(4, 5, 6), () => settled.push("second"));

    r.queue.flushSync();
    expect(r.pendingFrames()).toBe(0);
    expect(r.pendingTimers()).toBe(0);
    expect(r.writes.length).toBe(1);
    expect([...r.writes[0].bytes]).toEqual([1, 2, 3, 4, 5, 6]);
    r.writes[0].written();
    expect(settled).toEqual(["first", "second"]);
  });

  it("discard cancels timers and settles queued callbacks without writing", () => {
    const r = rig();
    const settled: string[] = [];
    r.queue.enqueue(Uint8Array.of(1, 2), () => settled.push("queued"));
    r.queue.discard();
    expect(r.writes.length).toBe(0);
    expect(r.pendingFrames()).toBe(0);
    expect(r.pendingTimers()).toBe(0);
    expect(settled).toEqual(["queued"]);

    r.queue.enqueue(Uint8Array.of(3), () => settled.push("after-discard"));
    expect(r.writes.length).toBe(0);
    expect(settled).toEqual(["queued", "after-discard"]);
  });

  it("settles callbacks and reports onError when the underlying write throws so output credit never leaks", () => {
    const r = rig();
    let released = false;
    r.failNextWith(new Error("xterm exploded"));
    r.queue.enqueue(Uint8Array.of(7, 8), () => {
      released = true;
    });
    r.fireFrame();
    expect(released).toBe(true);
    expect(r.errors.length).toBe(1);
  });
});

describe("rafWriteQueue leading-edge write", () => {
  // The shared rig builds its queue without `leadingBytes`; this one builds
  // the same fake frame clock around a queue that has it.
  function make(leadingBytes: number, budgetBytes = FRAME_WRITE_BUDGET_BYTES) {
    let nextId = 1;
    const frames = new Map<number, () => void>();
    const timers = new Map<number, () => void>();
    const writes: Array<{ bytes: number[]; written: () => void }> = [];
    const queue = createRafWriteQueue({
      leadingBytes,
      budgetBytes,
      write(bytes, written) {
        writes.push({ bytes: [...bytes], written });
      },
      raf(cb) {
        const id = nextId++;
        frames.set(id, () => cb(0));
        return id;
      },
      caf: (id) => void frames.delete(id),
      setTimer(run) {
        const id = nextId++;
        timers.set(id, run);
        return id;
      },
      clearTimer: (h) => void timers.delete(h as number),
    });
    return {
      queue,
      writes,
      frames: () => frames.size,
      fireFrame() {
        for (const [id, run] of [...frames]) {
          frames.delete(id);
          run();
        }
      },
      fireTimers() {
        for (const [id, run] of [...timers]) {
          timers.delete(id);
          run();
        }
      },
    };
  }

  it("writes a small chunk at once when nothing is queued", () => {
    const r = make(8);
    let settled = false;
    r.queue.enqueue(Uint8Array.of(1, 2, 3), () => { settled = true; });
    expect(r.writes.length).toBe(1);
    expect(r.writes[0].bytes).toEqual([1, 2, 3]);
    r.writes[0].written();
    expect(settled).toBe(true);
  });

  it("coalesces what arrives while the cooldown frame is pending, still in order", () => {
    const r = make(8);
    r.queue.enqueue(Uint8Array.of(1), () => {});
    r.queue.enqueue(Uint8Array.of(2), () => {});
    r.queue.enqueue(Uint8Array.of(3, 4), () => {});
    expect(r.writes.length).toBe(1);
    r.fireFrame();
    expect(r.writes.length).toBe(2);
    expect(r.writes[1].bytes).toEqual([2, 3, 4]);
  });

  it("writes at most once per frame: a chunk right after a frame's write waits for the next frame", () => {
    const r = make(8);
    r.queue.enqueue(Uint8Array.of(1), () => {});
    r.queue.enqueue(Uint8Array.of(2), () => {});
    r.fireFrame(); // writes [2]
    r.queue.enqueue(Uint8Array.of(3), () => {});
    expect(r.writes.length).toBe(2);
    r.fireFrame();
    expect(r.writes.length).toBe(3);
    expect(r.writes[2].bytes).toEqual([3]);
  });

  it("goes back to leading-edge once a quiet frame has passed", () => {
    const r = make(8);
    r.queue.enqueue(Uint8Array.of(1), () => {});
    r.fireFrame(); // nothing queued: cooldown ends
    expect(r.frames()).toBe(0);
    r.queue.enqueue(Uint8Array.of(2), () => {});
    expect(r.writes.length).toBe(2);
  });

  it("queues a chunk over the leading size, and the cooldown ends via the backstop when rAF is paused", () => {
    const r = make(4);
    r.queue.enqueue(Uint8Array.of(1, 2, 3, 4, 5), () => {});
    expect(r.writes.length).toBe(0);
    r.fireTimers();
    expect(r.writes.length).toBe(1);
    r.queue.enqueue(Uint8Array.of(9), () => {});
    r.fireTimers(); // rAF never fires: the backstop drains [9] and reopens the cooldown
    r.fireTimers(); // a quiet backstop tick ends the cooldown
    r.queue.enqueue(Uint8Array.of(8), () => {});
    expect(r.writes.map((w) => w.bytes)).toEqual([[1, 2, 3, 4, 5], [9], [8]]);
  });

  it("flushSync keeps order across a leading write and queued chunks, and discard settles the rest", () => {
    const r = make(8);
    const settled: string[] = [];
    r.queue.enqueue(Uint8Array.of(1), () => settled.push("a"));
    r.queue.enqueue(Uint8Array.of(2), () => settled.push("b"));
    r.queue.flushSync();
    expect(r.writes.map((w) => w.bytes)).toEqual([[1], [2]]);
    r.queue.enqueue(Uint8Array.of(3), () => settled.push("c"));
    expect(r.writes.length).toBe(3); // cooldown cleared by flushSync
    r.queue.enqueue(Uint8Array.of(4), () => settled.push("d"));
    r.queue.discard();
    expect(settled).toEqual(["d"]);
  });

  it("leaves a chunk for the frame when leadingWhen says it is not an echo", () => {
    let echo = false;
    let nextId = 1;
    const frames = new Map<number, () => void>();
    const writes: number[][] = [];
    const queue = createRafWriteQueue({
      leadingBytes: 8,
      leadingWhen: () => echo,
      write: (b, w) => { writes.push([...b]); w(); },
      raf(cb) { const id = nextId++; frames.set(id, () => cb(0)); return id; },
      caf: (id) => void frames.delete(id),
      setTimer: () => 0,
      clearTimer() {},
    });
    queue.enqueue(Uint8Array.of(1), () => {});
    expect(writes).toEqual([]);
    for (const run of [...frames.values()]) run();
    expect(writes).toEqual([[1]]);
    for (const run of [...frames.values()]) run(); // quiet frame ends the cooldown
    echo = true;
    queue.enqueue(Uint8Array.of(2), () => {});
    expect(writes).toEqual([[1], [2]]);
  });

  it("is off by default: the first chunk still waits for a frame", () => {
    const r = make(0);
    r.queue.enqueue(Uint8Array.of(1), () => {});
    expect(r.writes.length).toBe(0);
    r.fireFrame();
    expect(r.writes.length).toBe(1);
  });
});

describe("the pane's write queue", () => {
  it("opts into the leading-edge write", () => {
    const source = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalSession.svelte"),
      "utf8",
    );
    expect(LEADING_WRITE_MAX_BYTES).toBeLessThanOrEqual(8192);
    expect(source).toMatch(/createRafWriteQueue\(\{\s*leadingBytes: LEADING_WRITE_MAX_BYTES,\s*leadingWhen: \(\) => performance\.now\(\) - lastKeystrokeAt < ECHO_WINDOW_MS,/);
  });
});
